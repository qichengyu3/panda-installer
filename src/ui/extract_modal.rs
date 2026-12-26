//! 本地软件提取弹窗：桌面安装包/快捷方式列表、筛选条件与底部提取操作栏。

use crate::desktop::{DesktopSourceKind, ExtractStatus};
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Shadow, Stroke, Vec2};
use std::collections::HashSet;
use std::sync::atomic::Ordering;

use super::theme::*;
use super::{DesktopFilter, InstallerApp};

impl InstallerApp {
    fn render_desktop_extract_list(&mut self, ui: &mut egui::Ui, is_busy: bool) {
        if self.desktop_scan_rx.is_some() {
            // 在解析 .lnk 快捷方式的短暂等待期轻微平滑推进（上限 0.30，不越过真实进度阶段）
            let mut effective_target = self.desktop_scan_target_frac;
            if effective_target < 0.31 {
                if let Some(started) = self.desktop_scan_started_at {
                    let elapsed = started.elapsed().as_secs_f32();
                    let gentle_creep = (0.04 + elapsed * 0.14).min(0.30);
                    effective_target = effective_target.max(gentle_creep);
                }
            }
            let diff = effective_target - self.desktop_scan_display_frac;
            if diff > 0.001 {
                self.desktop_scan_display_frac =
                    (self.desktop_scan_display_frac + (diff * 0.22).max(0.004)).min(effective_target);
            }
            let bar_frac = self.desktop_scan_display_frac.clamp(0.0, 0.99);
            let detail_text = if self.desktop_scan_detail.is_empty() {
                "正在扫描桌面软件与安装包...".to_string()
            } else {
                self.desktop_scan_detail.clone()
            };

            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.add(egui::Image::new((
                        self.panda_avatar.id(),
                        Vec2::splat(64.0),
                    )));
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new("正在扫描桌面软件与安装包...")
                            .size(15.0)
                            .strong()
                            .color(UI_INK),
                    );
                    ui.add_space(14.0);
                    player_progress_bar(ui, bar_frac, 360.0, &detail_text, true);
                });
            });
            return;
        }

        if self.desktop_items.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new("桌面上没有发现可提取的安装包或快捷方式")
                        .size(14.0)
                        .color(UI_MUTED),
                );
            });
            return;
        }

        let query_lower = self.desktop_search.trim().to_lowercase();
        let filter = self.desktop_filter;

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for item in &mut self.desktop_items {
                    match filter {
                        DesktopFilter::All => {}
                        DesktopFilter::ExtractableOnly
                            if matches!(
                                item.status,
                                ExtractStatus::AlreadyExists | ExtractStatus::Done
                            ) =>
                        {
                            continue
                        }
                        DesktopFilter::InstallersOnly if !item.kind.is_direct_installer() => {
                            continue
                        }
                        DesktopFilter::ShortcutsOnly if item.kind.is_direct_installer() => continue,
                        _ => {}
                    }
                    if !query_lower.is_empty()
                        && !item.name.to_lowercase().contains(&query_lower)
                        && !item
                            .source_path
                            .display()
                            .to_string()
                            .to_lowercase()
                            .contains(&query_lower)
                    {
                        continue;
                    }

                    let is_active_blue = matches!(item.status, ExtractStatus::Extracting);
                    let is_failed = matches!(item.status, ExtractStatus::Failed(_));

                    let (row_bg, row_stroke, row_shadow) = if is_active_blue {
                        (
                            UI_ACTIVE_ROW_BG,
                            Stroke::new(1.5_f32, UI_BLUE),
                            Shadow {
                                offset: [0, 4],
                                blur: 14,
                                spread: 0,
                                color: Color32::from_rgba_unmultiplied(96, 165, 250, 52),
                            },
                        )
                    } else if is_failed {
                        (
                            UI_CORAL_SOFT,
                            Stroke::new(1.0_f32, UI_CORAL_BORDER),
                            Shadow::NONE,
                        )
                    } else if item.selected {
                        (
                            UI_SELECTED_BG,
                            Stroke::new(1.0_f32, Color32::from_rgb(214, 229, 255)),
                            Shadow::NONE,
                        )
                    } else {
                        (UI_WHITE, Stroke::NONE, Shadow::NONE)
                    };

                    let title_col = UI_INK;
                    let meta_col = if is_active_blue { UI_SLATE } else { UI_MUTED };

                    let hover_detail = match &item.kind {
                        DesktopSourceKind::ShortcutAppDir { app_dir, .. } => format!(
                            "启动程序: {}\n打包目录: {}\n提取为: {}",
                            item.source_path.display(),
                            app_dir.display(),
                            item.output_filename()
                        ),
                        _ => format!(
                            "源文件: {}\n提取为: {}",
                            item.source_path.display(),
                            item.output_filename()
                        ),
                    };

                    let card_resp = egui::Frame::NONE
                        .fill(row_bg)
                        .corner_radius(CornerRadius::same(10))
                        .stroke(row_stroke)
                        .shadow(row_shadow)
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add_enabled(
                                    !is_busy,
                                    egui::Checkbox::new(&mut item.selected, ""),
                                );
                                ui.add_space(4.0);

                                let (badge_txt, badge_bg, badge_fg) = if is_active_blue {
                                    (
                                        if item.kind.is_direct_installer() {
                                            "PKG"
                                        } else {
                                            "LNK"
                                        },
                                        UI_BLUE,
                                        UI_WHITE,
                                    )
                                } else if item.kind.is_direct_installer() {
                                    ("PKG", UI_BLUE_SOFT, UI_BLUE_TEXT)
                                } else {
                                    ("LNK", UI_CORAL_SOFT, UI_CORAL_TEXT)
                                };
                                mini_thumb(ui, badge_txt, badge_bg, badge_fg);
                                ui.add_space(8.0);

                                ui.vertical(|ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(&item.name)
                                                .size(14.0)
                                                .strong()
                                                .color(title_col),
                                        )
                                        .on_hover_text(&hover_detail);

                                        if let Some(ref ver) = item.version {
                                            ui.label(
                                                RichText::new(format!("v{}", ver))
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(UI_BLUE_TEXT),
                                            );
                                        }
                                    });

                                    ui.add_space(2.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "{}  ·  {}  ·  {}  ->  {}",
                                                item.source_location,
                                                item.kind.badge_label(),
                                                item.size_display(),
                                                item.output_filename()
                                            ))
                                            .size(11.5)
                                            .color(meta_col),
                                        )
                                        .on_hover_text(&hover_detail);

                                        if let Some(warn) = &item.warning {
                                            ui.label(
                                                RichText::new(format!("· {}", warn))
                                                    .size(11.5)
                                                    .color(UI_CORAL_TEXT),
                                            );
                                        }
                                    });

                                    if let ExtractStatus::Failed(ref err) = item.status {
                                        ui.add_space(4.0);
                                        ui.label(
                                            RichText::new(format!("失败原因：{}", err))
                                                .size(11.5)
                                                .strong()
                                                .color(UI_CORAL_TEXT),
                                        );
                                    }
                                });

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| match &item.status {
                                        ExtractStatus::Pending => {
                                            soft_badge(ui, "可提取", UI_BLUE_SOFT, UI_BLUE_TEXT);
                                        }
                                        ExtractStatus::AlreadyExists => {
                                            soft_badge(ui, "已有", UI_CORAL_SOFT, UI_CORAL_TEXT);
                                        }
                                        ExtractStatus::Extracting => {
                                            soft_badge(ui, "提取中", UI_BLUE, UI_WHITE);
                                        }
                                        ExtractStatus::Done => {
                                            soft_badge(ui, "已提取", UI_BLUE_SOFT, UI_BLUE_TEXT);
                                        }
                                        ExtractStatus::Skipped => {
                                            soft_badge(ui, "已取消", UI_SURFACE_SUBTLE, UI_MUTED);
                                        }
                                        ExtractStatus::Failed(err) => {
                                            soft_badge(ui, "失败", UI_CORAL_SOFT, UI_CORAL_TEXT)
                                                .on_hover_text(err);
                                        }
                                    },
                                );
                            });
                        });

                    if is_active_blue {
                        let r = card_resp.response.rect;
                        let accent = egui::Rect::from_min_max(
                            egui::pos2(r.min.x + 2.0, r.min.y + 8.0),
                            egui::pos2(r.min.x + 5.5, r.max.y - 8.0),
                        );
                        ui.painter()
                            .rect_filled(accent, CornerRadius::same(99), UI_BLUE_HOVER);
                    }

                    if !is_active_blue && !item.selected && !is_failed {
                        let rect = ui.available_rect_before_wrap();
                        ui.painter().line_segment(
                            [
                                egui::pos2(rect.min.x + 14.0, rect.min.y),
                                egui::pos2(rect.max.x - 14.0, rect.min.y),
                            ],
                            Stroke::new(1.0_f32, Color32::from_rgb(243, 245, 249)),
                        );
                    }
                    ui.add_space(4.0);
                }
            });
    }

    fn render_extract_bottom_bar(&mut self, ui: &mut egui::Ui) {
        let is_extracting = self.extract_worker.is_some();
        let selected_count = self
            .desktop_items
            .iter()
            .filter(|i| i.selected && self.desktop_item_matches_current_filter(i))
            .count();

        ui.horizontal(|ui| {
            // 左侧目标目录预览
            ui.vertical(|ui| {
                ui.label(RichText::new("提取入库").size(12.5).strong().color(UI_INK));
                let dest = if self.extract_category.trim().is_empty() {
                    "packages/ 根目录".to_string()
                } else {
                    format!("packages/{}", self.extract_category.trim())
                };
                ui.label(RichText::new(dest).size(11.0).color(UI_MUTED));
            });

            ui.add_space(18.0);

            if !is_extracting {
                let enabled = selected_count > 0 && !self.is_busy();
                if royal_primary_btn(
                    ui,
                    &format!("提取到软件包 ({})", selected_count),
                    enabled,
                )
                .clicked()
                {
                    self.start_extract();
                }
            } else if let Some(handle) = &self.extract_worker {
                if danger_btn(ui, "停止提取").clicked() {
                    handle.stop_all.store(true, Ordering::SeqCst);
                }
            }

            ui.add_space(16.0);

            let active_extracting = self
                .desktop_items
                .iter()
                .filter(|i| matches!(i.status, ExtractStatus::Extracting))
                .count();
            let progress = if self.total_to_extract > 0 {
                if active_extracting > 1 {
                    ((self.extracted_count as f32 + (active_extracting as f32 * 0.35))
                        / self.total_to_extract as f32)
                        .clamp(0.0, 0.99)
                } else {
                    ((self.extracted_count as f32 + self.current_extract_frac)
                        / self.total_to_extract as f32)
                        .clamp(0.0, 1.0)
                }
            } else {
                0.0
            };
            let text = if is_extracting && active_extracting > 1 {
                format!(
                    "并行 {} 项 · 已完成 {}/{} ({}%)",
                    active_extracting,
                    self.extracted_count,
                    self.total_to_extract,
                    (progress * 100.0).round() as i32
                )
            } else if is_extracting && !self.current_extract_detail.is_empty() {
                format!(
                    "{}/{} · {} ({}%)",
                    (self.extracted_count + 1).min(self.total_to_extract),
                    self.total_to_extract,
                    self.current_extract_detail,
                    (progress * 100.0).round() as i32
                )
            } else if self.total_to_extract > 0 {
                format!("已提取 {} / {}", self.extracted_count, self.total_to_extract)
            } else {
                format!("桌面 {} 项 · 已选 {} 项", self.desktop_items.len(), selected_count)
            };

            let bar_w = (ui.available_width() - 135.0).max(120.0);
            player_progress_bar(ui, progress, bar_w, &text, is_extracting);

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let t = if self.show_logs { "收起日志" } else { "日志" };
                if subtle_text_btn(ui, t).clicked() {
                    self.show_logs = !self.show_logs;
                }
                if self.show_logs && subtle_text_btn(ui, "清空").clicked() {
                    self.logs.clear();
                }
            });
        });
    }

    /// 独立的「本地软件提取」大弹窗（点击右上角橙色按钮打开，关闭即回到主装机界面，彻底不混淆）
    pub(super) fn render_extract_modal(&mut self, ctx: &egui::Context, is_busy: bool) {
        if !self.show_extract_modal {
            return;
        }

        let is_extracting = self.extract_worker.is_some();
        let has_top_modal = self.completion_modal.is_some()
            || self.rescan_modal.is_some()
            || self.conflict_guard_modal.is_some();
        let mut close_now = false;

        if !is_extracting && !has_top_modal && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            close_now = true;
        }

        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("extract_modal_backdrop"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (_, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(
                    screen,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(20, 28, 46, 88),
                );
                if resp.clicked() && !is_extracting && !has_top_modal {
                    close_now = true;
                }
            });

        let modal_w = (screen.width() * 0.88)
            .clamp(620.0, 1080.0)
            .min((screen.width() - 32.0).max(400.0));
        let modal_h = (screen.height() * 0.84)
            .clamp(420.0, 740.0)
            .min((screen.height() - 32.0).max(320.0));

        egui::Window::new("extract_modal_window")
            .order(egui::Order::Foreground)
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(modal_w, modal_h))
            .frame(
                egui::Frame::NONE
                    .fill(UI_WHITE)
                    .corner_radius(CornerRadius::same(16))
                    .stroke(Stroke::new(1.0_f32, UI_BORDER))
                    .shadow(Shadow {
                        offset: [0, 18],
                        blur: 44,
                        spread: 0,
                        color: Color32::from_rgba_unmultiplied(20, 28, 52, 46),
                    })
                    .inner_margin(Margin::symmetric(24, 18)),
            )
            .show(ctx, |ui| {
                ui.add_enabled_ui(!has_top_modal, |ui| {
                    // 1. 弹窗顶栏：标题 + 搜索框 + 重新扫描 + 关闭按钮
                    ui.horizontal(|ui| {
                        soft_badge(ui, "辅助工具", UI_CORAL_SOFT, UI_CORAL_TEXT);
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("本地软件提取")
                                .size(16.0)
                                .strong()
                                .color(UI_INK),
                        );
                        ui.label(
                            RichText::new("从本机桌面收集安装包或绿色软件入库")
                                .size(12.0)
                                .color(UI_MUTED),
                        );

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_enabled_ui(!is_extracting, |ui| {
                                if subtle_border_btn(ui, "关闭").clicked() {
                                    close_now = true;
                                }
                            });
                            ui.add_space(6.0);
                            ui.add_enabled_ui(!is_busy && self.desktop_scan_rx.is_none(), |ui| {
                                if subtle_text_btn(ui, "重新扫描")
                                    .on_hover_text("重新扫描桌面上的安装包与软件快捷方式")
                                    .clicked()
                                {
                                    self.trigger_desktop_scan();
                                }
                            });
                            ui.add_space(8.0);
                            egui::Frame::NONE
                                .fill(UI_WHITE)
                                .corner_radius(CornerRadius::same(99))
                                .stroke(Stroke::new(1.0_f32, UI_BORDER))
                                .inner_margin(Margin::symmetric(12, 5))
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.desktop_search)
                                            .frame(false)
                                            .hint_text(
                                                RichText::new("搜索桌面安装包或应用...")
                                                    .color(UI_MUTED),
                                            )
                                            .text_color(UI_INK)
                                            .font(egui::FontId::proportional(12.5))
                                            .desired_width(180.0),
                                    );
                                });
                        });
                    });

                    ui.add_space(12.0);

                    // 2. 筛选标签行 + 快捷选择
                    let total_cnt = self.desktop_items.len();
                    let extractable_cnt = self
                        .desktop_items
                        .iter()
                        .filter(|i| {
                            !matches!(
                                i.status,
                                ExtractStatus::AlreadyExists | ExtractStatus::Done
                            )
                        })
                        .count();
                    let inst_cnt = self
                        .desktop_items
                        .iter()
                        .filter(|i| i.kind.is_direct_installer())
                        .count();
                    let sc_cnt = total_cnt.saturating_sub(inst_cnt);

                    ui.horizontal(|ui| {
                        for (flt, label) in [
                            (DesktopFilter::All, format!("全部 ({})", total_cnt)),
                            (
                                DesktopFilter::ExtractableOnly,
                                format!("可提取 ({})", extractable_cnt),
                            ),
                            (DesktopFilter::InstallersOnly, format!("原安装包 ({})", inst_cnt)),
                            (DesktopFilter::ShortcutsOnly, format!("桌面软件 ({})", sc_cnt)),
                        ] {
                            if top_cat_pill(ui, &label, self.desktop_filter == flt).clicked() {
                                self.desktop_filter = flt;
                            }
                            ui.add_space(4.0);
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_enabled_ui(!is_busy, |ui| {
                                let visible_ids: HashSet<String> = self
                                    .desktop_items
                                    .iter()
                                    .filter(|i| self.desktop_item_matches_current_filter(i))
                                    .map(|i| i.id.clone())
                                    .collect();
                                if subtle_text_btn(ui, "全部不选").clicked() {
                                    for i in &mut self.desktop_items {
                                        i.selected = false;
                                    }
                                }
                                if subtle_text_btn(ui, "未提取").clicked() {
                                    let mut skipped_dup_lnk = 0usize;
                                    for i in &mut self.desktop_items {
                                        if visible_ids.contains(&i.id) {
                                            let is_unextracted = !matches!(
                                                i.status,
                                                ExtractStatus::AlreadyExists | ExtractStatus::Done
                                            );
                                            if is_unextracted && i.has_direct_installer {
                                                // 已有同名官方原安装包：自动跳过大体积快捷方式目录，避免重复提取两份
                                                i.selected = false;
                                                skipped_dup_lnk += 1;
                                            } else {
                                                i.selected = is_unextracted;
                                            }
                                        } else {
                                            // 清除其它隐藏标签页的残留勾选，确保所见即所得
                                            i.selected = false;
                                        }
                                    }
                                    if skipped_dup_lnk > 0 {
                                        self.toast_msg = Some(format!(
                                            "已优先勾选官方原安装包，自动跳过 {} 个重复的桌面快捷方式",
                                            skipped_dup_lnk
                                        ));
                                    }
                                }
                                if subtle_text_btn(ui, "全部选择").clicked() {
                                    for i in &mut self.desktop_items {
                                        // 仅勾选当前筛选标签下可见的项，并清除隐藏标签页的残留勾选
                                        i.selected = visible_ids.contains(&i.id);
                                    }
                                }
                            });
                        });
                    });

                    ui.add_space(8.0);

                    // 3. 扫描范围与打包选项行
                    ui.horizontal_wrapped(|ui| {
                        ui.add_enabled_ui(!is_busy && self.desktop_scan_rx.is_none(), |ui| {
                            let mut need_rescan = false;
                            if inline_dot_toggle(ui, "桌面安装包", self.scan_include_installers)
                                .clicked()
                            {
                                self.scan_include_installers = !self.scan_include_installers;
                                need_rescan = true;
                            }
                            ui.add_space(8.0);
                            if inline_dot_toggle(ui, "桌面软件(.lnk)", self.scan_include_shortcuts)
                                .clicked()
                            {
                                self.scan_include_shortcuts = !self.scan_include_shortcuts;
                                need_rescan = true;
                            }
                            ui.add_space(8.0);
                            if inline_dot_toggle(ui, "含下载目录", self.scan_include_downloads)
                                .clicked()
                            {
                                self.scan_include_downloads = !self.scan_include_downloads;
                                need_rescan = true;
                            }
                            if need_rescan {
                                self.trigger_desktop_scan();
                            }
                        });

                        ui.add_space(12.0);

                        ui.add_enabled_ui(!is_busy, |ui| {
                            if inline_dot_toggle(
                                ui,
                                if self.fast_pack_store {
                                    "极速归档"
                                } else {
                                    "省空间压缩"
                                },
                                self.fast_pack_store,
                            )
                            .clicked()
                            {
                                self.fast_pack_store = !self.fast_pack_store;
                            }
                            ui.add_space(8.0);
                            if inline_dot_toggle(
                                ui,
                                if self.move_instead_of_copy {
                                    "原包: 移动"
                                } else {
                                    "原包: 复制"
                                },
                                self.move_instead_of_copy,
                            )
                            .clicked()
                            {
                                self.move_instead_of_copy = !self.move_instead_of_copy;
                            }
                            if inline_dot_toggle(
                                ui,
                                &format!("并发提取 · {} 线程", self.extract_concurrency),
                                self.extract_concurrency > 1,
                            )
                            .on_hover_text("点击切换并发打包线程数（1~4 线程，默认 3 线程并行提速）")
                            .clicked()
                            {
                                self.extract_concurrency = if self.extract_concurrency >= 4 {
                                    1
                                } else {
                                    self.extract_concurrency + 1
                                };
                            }
                            ui.add_space(10.0);
                            ui.label(RichText::new("入库分类:").size(12.0).color(UI_MUTED));
                            egui::Frame::NONE
                                .fill(UI_WHITE)
                                .corner_radius(CornerRadius::same(99))
                                .stroke(Stroke::new(1.0_f32, UI_BORDER))
                                .inner_margin(Margin::symmetric(10, 3))
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.extract_category)
                                            .frame(false)
                                            .hint_text(RichText::new("留空放根目录").color(UI_MUTED))
                                            .text_color(UI_INK)
                                            .font(egui::FontId::proportional(11.5))
                                            .desired_width(82.0),
                                    );
                                });
                        });
                    });

                    ui.add_space(8.0);
                    let top_sep = ui.available_rect_before_wrap();
                    ui.painter().line_segment(
                        [
                            egui::pos2(top_sep.min.x, top_sep.min.y),
                            egui::pos2(top_sep.max.x, top_sep.min.y),
                        ],
                        Stroke::new(1.0_f32, Color32::from_rgb(240, 241, 247)),
                    );
                    ui.add_space(8.0);

                    // 4. 中间可滚动列表区（给底部操作栏预留固定高度）
                    let footer_reserve = 58.0;
                    let list_h = (ui.available_height() - footer_reserve).max(160.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(ui.available_width(), list_h),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            self.render_desktop_extract_list(ui, is_busy);
                        },
                    );

                    ui.add_space(8.0);
                    let bot_sep = ui.available_rect_before_wrap();
                    ui.painter().line_segment(
                        [
                            egui::pos2(bot_sep.min.x, bot_sep.min.y),
                            egui::pos2(bot_sep.max.x, bot_sep.min.y),
                        ],
                        Stroke::new(1.0_f32, Color32::from_rgb(240, 241, 247)),
                    );
                    ui.add_space(10.0);

                    // 5. 底部提取操作栏
                    self.render_extract_bottom_bar(ui);
                });
            });

        if close_now {
            self.show_extract_modal = false;
        }
    }
}
