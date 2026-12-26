use crate::model::{AppItem, InstallRelation};
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Shadow, Stroke, Vec2};
use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Command;

use super::{
    player_progress_bar, royal_primary_btn, soft_badge, subtle_border_btn, InstallerApp,
    RescanModalState, RescanSummary, UI_BLUE_SOFT, UI_BLUE_TEXT, UI_BORDER, UI_CORAL,
    UI_CORAL_SOFT, UI_CORAL_TEXT, UI_INK, UI_MUTED, UI_SLATE, UI_SURFACE_SUBTLE, UI_WHITE,
};

impl InstallerApp {
    /// 「重新扫描」专属加载与扫描情况汇总弹窗（磨砂玻璃风格 + 浅蓝/浅红双色）
    pub(super) fn render_rescan_modal(&mut self, ctx: &egui::Context) {
        if self.rescan_modal.is_none() {
            return;
        }

        // 先处理扫描中的平滑进度推进与阶段切换
        let mut promote_summary: Option<RescanSummary> = None;
        let is_scanning = matches!(self.rescan_modal, Some(RescanModalState::Scanning { .. }));
        if let Some(RescanModalState::Scanning {
            target_frac,
            display_frac,
            started_at,
            finished_pending,
            ..
        }) = &mut self.rescan_modal
        {
            let elapsed = started_at.elapsed().as_secs_f32();
            if finished_pending.is_some() {
                // 扫描已完成：用约 0.36s 丝滑跑满到 100%，既有清晰进度反馈又不拖慢操作
                let time_frac = (elapsed / 0.36).clamp(0.0, 1.0);
                let step_target = time_frac.max(*display_frac);
                *display_frac = (*display_frac + ((step_target - *display_frac) * 0.35).max(0.035))
                    .min(1.0);
                if *display_frac >= 0.995 && elapsed >= 0.34 {
                    promote_summary = finished_pending.take();
                }
            } else {
                let effective = target_frac.max((0.06 + elapsed * 0.35).min(0.88));
                let diff = effective - *display_frac;
                if diff > 0.001 {
                    *display_frac = (*display_frac + (diff * 0.25).max(0.01)).min(effective);
                }
            }
        }
        if let Some(summary) = promote_summary {
            self.rescan_modal = Some(RescanModalState::Summary(summary));
        }

        let Some(state_snapshot) = self.rescan_modal.clone() else {
            return;
        };

        let mut close_now = false;
        if !is_scanning
            && ctx.input(|i| i.key_pressed(egui::Key::Escape) || i.key_pressed(egui::Key::Enter))
        {
            close_now = true;
        }

        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("rescan_modal_backdrop"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (_, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(
                    screen,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(24, 34, 56, 76),
                );
                if resp.clicked() && !is_scanning {
                    close_now = true;
                }
            });

        let modal_frame = egui::Frame::NONE
            .fill(UI_WHITE)
            .corner_radius(CornerRadius::same(16))
            .stroke(Stroke::new(1.0_f32, UI_BORDER))
            .shadow(Shadow {
                offset: [0, 16],
                blur: 40,
                spread: 0,
                color: Color32::from_rgba_unmultiplied(20, 30, 60, 42),
            })
            .inner_margin(Margin::symmetric(26, 22));

        match state_snapshot {
            RescanModalState::Scanning {
                display_frac,
                detail,
                ..
            } => {
                egui::Window::new("rescan_modal_card")
                    .order(egui::Order::Tooltip)
                    .title_bar(false)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .fixed_size(Vec2::new(430.0, 210.0))
                    .frame(modal_frame)
                    .show(ctx, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.add(egui::Image::new((
                                self.panda_avatar.id(),
                                Vec2::splat(48.0),
                            )));
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new("正在重新扫描软件包...")
                                    .size(16.5)
                                    .strong()
                                    .color(UI_INK),
                            );
                            ui.add_space(4.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(self.packages_dir.display().to_string())
                                        .monospace()
                                        .size(11.0)
                                        .color(UI_MUTED),
                                )
                                .truncate(),
                            );
                            ui.add_space(16.0);
                            player_progress_bar(ui, display_frac, 360.0, &detail, true);
                        });
                    });
            }
            RescanModalState::Summary(s) => {
                let has_ver_hints = s.upgradable > 0 || s.downgrade_risk > 0;
                let modal_h = if has_ver_hints { 316.0 } else { 286.0 };

                egui::Window::new("rescan_modal_card")
                    .order(egui::Order::Tooltip)
                    .title_bar(false)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .fixed_size(Vec2::new(450.0, modal_h))
                    .frame(modal_frame)
                    .show(ctx, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.add(egui::Image::new((
                                self.panda_avatar.id(),
                                Vec2::splat(46.0),
                            )));
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("重新扫描完成")
                                    .size(17.5)
                                    .strong()
                                    .color(UI_INK),
                            );
                            ui.add_space(3.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(self.packages_dir.display().to_string())
                                        .monospace()
                                        .size(11.0)
                                        .color(UI_MUTED),
                                )
                                .truncate(),
                            );
                            ui.add_space(14.0);

                            // 核心三项扫描统计（浅蓝 / 浅红双色）
                            ui.horizontal(|ui| {
                                let row_w = 278.0;
                                let pad = ((ui.available_width() - row_w) * 0.5).max(0.0);
                                ui.add_space(pad);
                                soft_badge(
                                    ui,
                                    &format!("共发现 {} 个", s.total),
                                    UI_BLUE_SOFT,
                                    UI_BLUE_TEXT,
                                );
                                soft_badge(
                                    ui,
                                    &format!("可安装 {} 个", s.installable),
                                    UI_BLUE_SOFT,
                                    UI_BLUE_TEXT,
                                );
                                soft_badge(
                                    ui,
                                    &format!("已安装 {} 个", s.installed),
                                    UI_CORAL_SOFT,
                                    UI_CORAL_TEXT,
                                );
                            });

                            if has_ver_hints {
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    let badges_cnt = usize::from(s.upgradable > 0)
                                        + usize::from(s.downgrade_risk > 0);
                                    let row_w = badges_cnt as f32 * 116.0;
                                    let pad = ((ui.available_width() - row_w) * 0.5).max(0.0);
                                    ui.add_space(pad);
                                    if s.upgradable > 0 {
                                        soft_badge(
                                            ui,
                                            &format!("可升级 {} 个", s.upgradable),
                                            UI_BLUE_SOFT,
                                            UI_BLUE_TEXT,
                                        );
                                    }
                                    if s.downgrade_risk > 0 {
                                        soft_badge(
                                            ui,
                                            &format!("⚠ 本机更新 {} 个", s.downgrade_risk),
                                            UI_CORAL_SOFT,
                                            UI_CORAL_TEXT,
                                        );
                                    }
                                });
                            }

                            ui.add_space(14.0);

                            // 详细情况卡片：变动情况 + 包格式统计 + 耗时
                            egui::Frame::NONE
                                .fill(UI_SURFACE_SUBTLE)
                                .corner_radius(CornerRadius::same(10))
                                .stroke(Stroke::new(1.0_f32, UI_BORDER))
                                .inner_margin(Margin::symmetric(14, 10))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.with_layout(
                                        egui::Layout::top_down(egui::Align::LEFT),
                                        |ui| {
                                            let mut delta_parts: Vec<String> = Vec::new();
                                            if s.added > 0 {
                                                delta_parts.push(format!("新增 +{}", s.added));
                                            }
                                            if s.removed > 0 {
                                                delta_parts.push(format!("移除 -{}", s.removed));
                                            }
                                            if s.status_changed > 0 {
                                                delta_parts.push(format!(
                                                    "状态更新 {} 项",
                                                    s.status_changed
                                                ));
                                            }
                                            let delta_line = if delta_parts.is_empty() {
                                                "本次变化：安装包与本机状态无变动（已是最新）"
                                                    .to_string()
                                            } else {
                                                format!("本次变化：{}", delta_parts.join(" · "))
                                            };
                                            ui.label(
                                                RichText::new(delta_line)
                                                    .size(12.0)
                                                    .color(UI_INK),
                                            );
                                            ui.add_space(4.0);
                                            ui.label(
                                                RichText::new(format!(
                                                    "格式分布：EXE {} 个 · MSI {} 个 · ZIP 绿色包 {} 个（耗时 {} ms）",
                                                    s.exe_cnt, s.msi_cnt, s.zip_cnt, s.elapsed_ms
                                                ))
                                                .size(11.5)
                                                .color(UI_SLATE),
                                            );
                                        },
                                    );
                                });

                            ui.add_space(16.0);

                            if royal_primary_btn(ui, "知道了", true).clicked() {
                                close_now = true;
                            }
                        });
                    });
            }
        }

        if close_now {
            self.rescan_modal = None;
        }
    }

    pub(super) fn render_completion_modal(&mut self, ctx: &egui::Context) {
        let Some(modal) = self.completion_modal.clone() else {
            return;
        };

        let mut close_now = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut goto_install = false;
        let mut open_dir = false;
        let mut open_report = false;

        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("completion_modal_backdrop"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (_, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(
                    screen,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(30, 34, 43, 85),
                );
                if resp.clicked() {
                    close_now = true;
                }
            });

        let has_failures = !modal.failed_details.is_empty();
        let has_reboots = !modal.reboot_items.is_empty();
        let modal_w = if has_failures || has_reboots { 540.0 } else { 400.0 };
        let desired_fail_h = if has_failures {
            ((modal.failed_details.len() as f32) * 56.0).clamp(68.0, 210.0)
        } else {
            0.0
        };
        let reboot_extra_h = if has_reboots { 44.0 } else { 0.0 };
        let avail_h = (ctx.screen_rect().height() - 28.0).max(360.0);
        let modal_h = if has_failures {
            (268.0 + desired_fail_h + reboot_extra_h).min(avail_h)
        } else {
            (244.0 + reboot_extra_h).min(avail_h)
        };
        let fail_scroll_h = (modal_h - 268.0 - reboot_extra_h).clamp(80.0, 220.0);

        egui::Window::new("completion_modal_card")
            .order(egui::Order::Tooltip)
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(modal_w, modal_h))
            .frame(
                egui::Frame::NONE
                    .fill(UI_WHITE)
                    .corner_radius(CornerRadius::same(16))
                    .shadow(Shadow {
                        offset: [0, 16],
                        blur: 40,
                        spread: 0,
                        color: Color32::from_rgba_unmultiplied(20, 30, 60, 42),
                    })
                    .stroke(Stroke::new(1.0_f32, UI_BORDER))
                    .inner_margin(Margin::symmetric(26, 22)),
            )
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add(egui::Image::new((
                        self.panda_avatar.id(),
                        Vec2::splat(48.0),
                    )));
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new(&modal.title)
                            .size(18.0)
                            .strong()
                            .color(if has_failures { UI_CORAL } else { UI_INK }),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(&modal.subtitle)
                                .monospace()
                                .size(11.5)
                                .color(UI_MUTED),
                        )
                        .truncate(),
                    );
                    ui.add_space(14.0);

                    ui.horizontal(|ui| {
                        let row_w = 225.0;
                        let pad = ((ui.available_width() - row_w) * 0.5).max(0.0);
                        ui.add_space(pad);
                        soft_badge(ui, &format!("成功 {}", modal.success), UI_BLUE_SOFT, UI_BLUE_TEXT);
                        soft_badge(ui, &format!("失败 {}", modal.failed), UI_CORAL_SOFT, UI_CORAL_TEXT);
                        soft_badge(ui, &format!("跳过 {}", modal.skipped), UI_SURFACE_SUBTLE, UI_SLATE);
                    });

                    if has_reboots {
                        ui.add_space(10.0);
                        egui::Frame::NONE
                            .fill(UI_BLUE_SOFT)
                            .corner_radius(CornerRadius::same(8))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(191, 219, 254)))
                            .inner_margin(Margin::symmetric(12, 6))
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!(
                                            "需重启系统生效 ({})：{}",
                                            modal.reboot_items.len(),
                                            modal.reboot_items.join("、")
                                        ))
                                        .size(11.5)
                                        .color(UI_BLUE_TEXT),
                                    )
                                    .truncate(),
                                );
                            });
                    }

                    if has_failures {
                        ui.add_space(12.0);
                        egui::Frame::NONE
                            .fill(UI_CORAL_SOFT)
                            .corner_radius(CornerRadius::same(10))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(252, 202, 202)))
                            .inner_margin(Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                let bar_vis = if modal.failed_details.len() > 3 {
                                    egui::scroll_area::ScrollBarVisibility::AlwaysVisible
                                } else {
                                    egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded
                                };
                                egui::ScrollArea::vertical()
                                    .max_height(fail_scroll_h)
                                    .auto_shrink([false, false])
                                    .scroll_bar_visibility(bar_vis)
                                    .show(ui, |ui| {
                                        ui.with_layout(
                                            egui::Layout::top_down(egui::Align::LEFT),
                                            |ui| {
                                                for (name, reason) in &modal.failed_details {
                                                    ui.label(
                                                        RichText::new(format!("• {}", name))
                                                            .size(12.0)
                                                            .strong()
                                                            .color(UI_INK),
                                                    );
                                                    ui.label(
                                                        RichText::new(format!("  {}", reason))
                                                            .size(11.5)
                                                            .color(UI_CORAL),
                                                    );
                                                    ui.add_space(4.0);
                                                }
                                            },
                                        );
                                    });
                            });
                    }

                    ui.add_space(16.0);

                    ui.horizontal(|ui| {
                        let btn_row_w = if modal.is_extract {
                            290.0
                        } else if modal.report_path.is_some() {
                            315.0
                        } else {
                            180.0
                        };
                        let pad = ((ui.available_width() - btn_row_w) * 0.5).max(0.0);
                        ui.add_space(pad);
                        if modal.is_extract && royal_primary_btn(ui, "去装机列表", true).clicked() {
                            goto_install = true;
                            close_now = true;
                        }
                        if modal.report_path.is_some()
                            && royal_primary_btn(ui, "查看排查报告", true).clicked()
                        {
                            open_report = true;
                        }
                        if subtle_border_btn(ui, "打开目录").clicked() {
                            open_dir = true;
                        }
                        if subtle_border_btn(ui, "知道了").clicked() {
                            close_now = true;
                        }
                    });
                });
            });

        if open_report {
            if let Some(ref rp) = modal.report_path {
                let _ = Command::new(crate::model::win_system_exe(r"System32\notepad.exe"))
                    .arg(rp)
                    .spawn();
            }
        }
        if open_dir {
            let target_dir = if modal.is_extract {
                self.packages_dir.clone()
            } else {
                PathBuf::from(self.install_dir.trim())
            };
            let _ = std::fs::create_dir_all(&target_dir);
            let _ = Command::new(crate::model::win_system_exe("explorer.exe"))
                .arg(&target_dir)
                .spawn();
        }
        if goto_install {
            self.show_extract_modal = false;
        }
        if close_now {
            self.completion_modal = None;
        }
    }

    pub(super) fn render_conflict_guard_modal(&mut self, ctx: &egui::Context) {
        let Some(modal) = self.conflict_guard_modal.clone() else {
            return;
        };

        let mut action: Option<&'static str> = if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            Some("cancel")
        } else {
            None
        };

        // 全屏点击拦截遮罩（Foreground）+ 弹窗主体（Tooltip），杜绝穿透修改主列表导致确认清单与实装队列错位
        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("conflict_guard_backdrop"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (_, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(
                    screen,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(30, 34, 43, 88),
                );
                if resp.clicked() {
                    action = Some("cancel");
                }
            });

        egui::Window::new("conflict_guard_modal")
            .order(egui::Order::Tooltip)
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(500.0, 0.0))
            .frame(
                egui::Frame::NONE
                    .fill(UI_WHITE)
                    .corner_radius(CornerRadius::same(16))
                    .stroke(Stroke::new(1.0_f32, UI_BORDER))
                    .shadow(Shadow {
                        offset: [0, 16],
                        blur: 40,
                        spread: 0,
                        color: Color32::from_rgba_unmultiplied(20, 24, 48, 42),
                    })
                    .inner_margin(Margin::same(24)),
            )
            .show(ctx, |ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        soft_badge(ui, "商用防覆盖保护", UI_CORAL_SOFT, UI_CORAL_TEXT);
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(format!(
                                "检测到 {} 款已勾选软件在本机已存在",
                                modal.conflicts.len()
                            ))
                            .size(15.5)
                            .strong()
                            .color(UI_INK),
                        );
                    });
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "为防止覆盖已有用户数据或发生版本降级，请确认处理方式（ZIP 便携包即使强制覆盖也会先自动备份原目录为 .bak）。",
                        )
                        .size(12.0)
                        .color(UI_SLATE),
                    );
                    ui.add_space(12.0);

                    egui::Frame::NONE
                        .fill(UI_SURFACE_SUBTLE)
                        .corner_radius(CornerRadius::same(10))
                        .stroke(Stroke::new(1.0_f32, UI_BORDER))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .max_height(180.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    for c in &modal.conflicts {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(&c.name)
                                                    .size(12.5)
                                                    .strong()
                                                    .color(UI_INK),
                                            );
                                            let (tag, bg, fg) = match c.relation {
                                                InstallRelation::DowngradeRisk => {
                                                    ("⚠ 降级风险", UI_CORAL_SOFT, UI_CORAL_TEXT)
                                                }
                                                InstallRelation::CanUpgrade => {
                                                    ("可升级", UI_BLUE_SOFT, UI_BLUE_TEXT)
                                                }
                                                InstallRelation::SameVersion => {
                                                    ("同版本", UI_CORAL_SOFT, UI_CORAL_TEXT)
                                                }
                                                _ => ("本机已有", UI_CORAL_SOFT, UI_CORAL_TEXT),
                                            };
                                            soft_badge(ui, tag, bg, fg);
                                            if c.is_zip {
                                                ui.label(
                                                    RichText::new("覆盖前自动备份旧目录")
                                                        .size(11.0)
                                                        .color(UI_MUTED),
                                                );
                                            }
                                        });
                                        let ver_line = match (&c.local_ver, &c.pkg_ver) {
                                            (Some(lv), Some(pv)) => {
                                                format!("本机 v{}  →  安装包 v{}  ·  {}", lv, pv, c.source)
                                            }
                                            (Some(lv), None) => {
                                                format!("本机 v{}  ·  {}", lv, c.source)
                                            }
                                            (None, Some(pv)) => {
                                                format!("安装包 v{}  ·  {}", pv, c.source)
                                            }
                                            (None, None) => c.source.clone(),
                                        };
                                        ui.label(
                                            RichText::new(ver_line).size(11.0).color(UI_SLATE),
                                        );
                                        ui.add_space(6.0);
                                    }
                                });
                        });

                    ui.add_space(16.0);

                    ui.horizontal(|ui| {
                        if modal.safe_uninstalled_count > 0 {
                            let safe_label =
                                format!("仅装未装 ({} 款)", modal.safe_uninstalled_count);
                            if royal_primary_btn(ui, &safe_label, true).clicked() {
                                action = Some("skip_installed");
                            }
                            ui.add_space(8.0);
                        }
                        if subtle_border_btn(ui, "仍要覆盖/升级").clicked() {
                            action = Some("force_all");
                        }
                        ui.add_space(8.0);
                        if subtle_border_btn(ui, "取消").clicked() {
                            action = Some("cancel");
                        }
                    });
                });
            });

        match action {
            Some("skip_installed") => {
                self.conflict_guard_modal = None;
                let safe_list: Vec<AppItem> = modal
                    .snapshot_items
                    .into_iter()
                    .filter(|i| !i.installed_locally)
                    .collect();
                let safe_keys: HashSet<&str> =
                    safe_list.iter().map(|i| i.rel_path.as_str()).collect();
                for item in &mut self.items {
                    if item.installed_locally && !safe_keys.contains(item.rel_path.as_str()) {
                        item.selected = false;
                    }
                }
                self.launch_install_queue(safe_list);
            }
            Some("force_all") => {
                self.conflict_guard_modal = None;
                self.launch_install_queue(modal.snapshot_items);
            }
            Some("cancel") => {
                self.conflict_guard_modal = None;
            }
            _ => {}
        }
    }
}
