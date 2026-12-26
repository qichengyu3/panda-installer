//! 主界面视图渲染：顶部工具栏、筛选与开关控制条、软件包列表及底部装机操作栏。

use crate::model::{InstallRelation, InstallStatus};
use crate::scanner::rename_packages_with_versions;
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Shadow, Stroke, Vec2};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::process::Command;
use std::sync::atomic::Ordering;

use super::theme::*;
use super::InstallerApp;

impl InstallerApp {
    pub(super) fn render_topbar(&mut self, ui: &mut egui::Ui, is_busy: bool) {
        ui.horizontal(|ui| {
            // 左侧品牌区（与左栏对齐）
            ui.add(egui::Image::new((
                self.panda_avatar.id(),
                Vec2::splat(30.0),
            )));
            ui.add_space(6.0);
            ui.label(RichText::new("熊猫装机盒").size(15.5).strong().color(UI_INK));
            ui.label(
                RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                    .size(11.0)
                    .color(UI_MUTED),
            );

            ui.add_space(28.0);

            // 中左：标志性极简圆角药丸搜索框（1px 淡灰描边 + 纯白底）
            let search_w = (ui.available_width() * 0.34).clamp(180.0, 290.0);
            egui::Frame::NONE
                .fill(UI_WHITE)
                .corner_radius(CornerRadius::same(99))
                .stroke(Stroke::new(1.0_f32, UI_BORDER))
                .inner_margin(Margin::symmetric(14, 6))
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.search_query)
                            .frame(false)
                            .hint_text(RichText::new("搜索软件包名称或文件名...").color(UI_MUTED))
                            .text_color(UI_INK)
                            .font(egui::FontId::proportional(13.0))
                            .desired_width(search_w),
                    );
                });

            // 最右侧：醒目的橙色「本地软件提取」独立弹窗入口在最右上角，其左侧为「重新扫描」「安装到」
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_enabled_ui(!is_busy, |ui| {
                    let extract_label = if self.desktop_scanned_once {
                        format!("本地软件提取 ({})", self.desktop_items.len())
                    } else {
                        "本地软件提取".to_string()
                    };
                    if top_extract_action_btn(ui, &extract_label, self.show_extract_modal)
                        .on_hover_text("打开独立提取窗口：从本机桌面收集安装包或打包已装软件到 packages 目录")
                        .clicked()
                    {
                        self.show_extract_modal = true;
                        if !self.desktop_scanned_once {
                            self.trigger_desktop_scan();
                        }
                    }

                    ui.add_space(10.0);

                    if subtle_text_btn(ui, "重新扫描")
                        .on_hover_text("重新扫描当前软件包目录中的安装包、版本号与本机已安装状态")
                        .clicked()
                    {
                        self.rescan_packages_with_modal();
                    }
                    ui.add_space(6.0);
                    let dir_btn_label = format!("安装到: {}", self.install_dir);
                    let dir_btn = egui::Button::new(
                        RichText::new(dir_btn_label)
                            .size(12.0)
                            .color(UI_INK),
                    )
                    .fill(UI_SURFACE_SUBTLE)
                    .stroke(Stroke::new(1.0_f32, UI_BORDER))
                    .corner_radius(CornerRadius::same(99));
                    if ui
                        .add(dir_btn)
                        .on_hover_text(format!(
                            "点击更改软件默认安装目录\n当前目标位置：{}",
                            self.install_dir
                        ))
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        self.pick_install_dir();
                    }
                });
            });
        });
    }

    /// 主界面顶部两行极简控制条（第1行：全部 / 可安装 / 已安装 + 快捷勾选；第2行：极简圆点选项开关）
    pub(super) fn render_top_filter_and_options(&mut self, ui: &mut egui::Ui, is_busy: bool) {
        // 第 1 行：分类/筛选（皇室蓝蓝光激活条）+ 右侧快捷选择
        ui.horizontal(|ui| {
            // 单次遍历汇总各状态与子目录分组数量，避免每帧重复克隆与多轮扫描
            let total_cnt = self.items.len();
            let mut installed_cnt = 0usize;
            let mut folder_counts: BTreeMap<String, usize> = BTreeMap::new();
            for item in &self.items {
                if item.installed_locally {
                    installed_cnt += 1;
                }
                if item.category != "默认"
                    && item.category != "桌面提取"
                    && item.category != "本地软件提取"
                {
                    *folder_counts.entry(item.category.clone()).or_insert(0) += 1;
                }
            }
            let installable_cnt = total_cnt.saturating_sub(installed_cnt);

            for (cat, count, tip) in [
                ("全部", total_cnt, "显示软件包目录中的全部安装包"),
                ("可安装", installable_cnt, "本机尚未安装，可直接一键安装的软件包"),
                ("已安装", installed_cnt, "软件包与本机已安装软件重合的项目"),
            ] {
                let active = self.selected_category == cat;
                if top_cat_pill(ui, &format!("{} ({})", cat, count), active)
                    .on_hover_text(tip)
                    .clicked()
                {
                    self.selected_category = cat.to_string();
                }
                ui.add_space(4.0);
            }

            if !folder_counts.is_empty() {
                ui.add_space(4.0);
                let (sep_rect, _) =
                    ui.allocate_exact_size(Vec2::new(1.0, 16.0), egui::Sense::hover());
                ui.painter()
                    .rect_filled(sep_rect, CornerRadius::ZERO, UI_BORDER);
                ui.add_space(6.0);

                for (cat, count) in folder_counts {
                    let active = self.selected_category == cat;
                    if top_cat_pill(ui, &format!("分组·{} ({})", cat, count), active).clicked() {
                        self.selected_category = cat;
                    }
                    ui.add_space(4.0);
                }
            }

            if let Some(ref msg) = self.toast_msg {
                ui.add_space(10.0);
                ui.label(RichText::new(msg).size(12.0).color(UI_BLUE));
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_enabled_ui(!is_busy, |ui| {
                    let visible_keys: HashSet<String> = self
                        .items
                        .iter()
                        .filter(|i| self.item_matches_current_filter(i))
                        .map(|i| i.rel_path.clone())
                        .collect();

                    if subtle_text_btn(ui, "全不选")
                        .on_hover_text("取消当前筛选列表中的所有勾选")
                        .clicked()
                    {
                        for i in &mut self.items {
                            if visible_keys.contains(&i.rel_path) {
                                i.selected = false;
                            }
                        }
                    }
                    if subtle_text_btn(ui, "仅选可装")
                        .on_hover_text("仅勾选当前筛选列表中尚未安装的软件")
                        .clicked()
                    {
                        for i in &mut self.items {
                            if visible_keys.contains(&i.rel_path) {
                                i.selected = !i.installed_locally;
                            }
                        }
                    }
                    if subtle_text_btn(ui, "全选")
                        .on_hover_text("全选当前筛选列表中的所有软件")
                        .clicked()
                    {
                        for i in &mut self.items {
                            if visible_keys.contains(&i.rel_path) {
                                i.selected = true;
                            }
                        }
                    }
                    let missing_ver_cnt = self
                        .items
                        .iter()
                        .filter(|i| i.filename_missing_version())
                        .count();
                    if missing_ver_cnt > 0 {
                        ui.add_space(4.0);
                        if top_soft_action(ui, &format!("补全版本号 ({})", missing_ver_cnt))
                            .clicked()
                        {
                            let (renamed, renamed_pairs, rename_logs) =
                                rename_packages_with_versions(&self.items);
                            for l in rename_logs {
                                self.push_log(l);
                            }
                            if renamed > 0 {
                                // 先原地同步 rel_path 并写入 apps.toml，保证手写静默参数与勾选状态不因重命名丢失
                                let rename_map: HashMap<String, String> =
                                    renamed_pairs.into_iter().collect();
                                for it in &mut self.items {
                                    if let Some(new_rel) = rename_map.get(&it.rel_path) {
                                        it.rel_path = new_rel.clone();
                                    }
                                }
                                self.auto_save_config();
                                self.trigger_packages_scan(false);
                                self.toast_msg =
                                    Some(format!("已补全 {} 个文件名版本号", renamed));
                            }
                        }
                    }
                });
            });
        });

        ui.add_space(8.0);

        // 第 2 行：极简无框圆点选项行（整齐排布在上方，干净清爽）
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(!is_busy, |ui| {
                if inline_dot_toggle(ui, "自动写入路径", self.apply_install_dir)
                    .on_hover_text("自动向 Inno / NSIS / MSI 传入统一安装目录")
                    .clicked()
                {
                    self.apply_install_dir = !self.apply_install_dir;
                    self.auto_save_config();
                }
                ui.add_space(10.0);
                if inline_dot_toggle(ui, "ZIP 建快捷方式", self.create_shortcut_for_zip)
                    .on_hover_text("解压绿色包后自动批量生成桌面快捷方式")
                    .clicked()
                {
                    self.create_shortcut_for_zip = !self.create_shortcut_for_zip;
                    self.auto_save_config();
                }
                ui.add_space(10.0);
                if inline_dot_toggle(
                    ui,
                    &format!("并发解压 · {} 线程", self.zip_concurrency),
                    self.zip_concurrency > 1,
                )
                .on_hover_text(
                    "点击切换 ZIP 并发解压线程数（1~4；虚拟机推荐 2，NVMe 推荐 3~4）",
                )
                .clicked()
                {
                    self.zip_concurrency = (self.zip_concurrency % 4) + 1;
                    self.auto_save_config();
                }
            });

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let pkg_label = format!("包仓库: {}", self.packages_dir.display());
                let resp = ui
                    .add(
                        egui::Label::new(
                            RichText::new(pkg_label)
                                .monospace()
                                .size(11.0)
                                .color(UI_MUTED),
                        )
                        .truncate()
                        .sense(egui::Sense::click()),
                    )
                    .on_hover_text("安装包来源目录（存放待装软件包的 packages 文件夹，点击打开）")
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if resp.clicked() {
                    let _ = Command::new(crate::model::win_system_exe("explorer.exe"))
                        .arg(&self.packages_dir)
                        .spawn();
                }
            });
        });

        ui.add_space(8.0);
        if let Some(notice) = self.uac_identity_notice.clone() {
            let mut dismiss = false;
            egui::Frame::NONE
                .fill(UI_BLUE_SOFT)
                .corner_radius(CornerRadius::same(8))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(191, 219, 254)))
                .inner_margin(Margin::symmetric(12, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&notice).size(11.5).color(UI_BLUE_TEXT));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if subtle_text_btn(ui, "知道了").clicked() {
                                dismiss = true;
                            }
                        });
                    });
                });
            if dismiss {
                self.uac_identity_notice = None;
            }
            ui.add_space(6.0);
        }
        let line_rect = ui.available_rect_before_wrap();
        ui.painter().line_segment(
            [
                egui::pos2(line_rect.min.x, line_rect.min.y),
                egui::pos2(line_rect.max.x, line_rect.min.y),
            ],
            Stroke::new(1.0_f32, Color32::from_rgb(240, 241, 247)),
        );
    }

    pub(super) fn render_install_list(&mut self, ui: &mut egui::Ui, is_busy: bool) {
        if self.items.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.add(egui::Image::new((
                        self.panda_avatar.id(),
                        Vec2::splat(64.0),
                    )));
                    ui.add_space(12.0);
                    ui.label(RichText::new("当前软件包目录为空").size(16.0).strong().color(UI_INK));
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(self.packages_dir.display().to_string())
                            .monospace()
                            .size(12.0)
                            .color(UI_MUTED),
                    );
                });
            });
            return;
        }

        let query_lower = self.search_query.trim().to_lowercase();
        let active_cat = self.selected_category.clone();

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for item in &mut self.items {
                    match active_cat.as_str() {
                        "全部" => {}
                        "可安装" if item.installed_locally => continue,
                        "已安装" if !item.installed_locally => continue,
                        "可安装" | "已安装" => {}
                        other if item.category != other => continue,
                        _ => {}
                    }
                    if !query_lower.is_empty()
                        && !item.name.to_lowercase().contains(&query_lower)
                        && !item.rel_path.to_lowercase().contains(&query_lower)
                    {
                        continue;
                    }

                    let is_active_blue = matches!(item.status, InstallStatus::Installing);
                    let is_failed = matches!(item.status, InstallStatus::Failed(_));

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

                                // 圆角类型缩略图标（运行中转为实心浅蓝白字高亮，绝不发青发糊）
                                kind_thumb_badge(ui, &item.kind, is_active_blue);
                                ui.add_space(8.0);

                                ui.vertical(|ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(&item.name)
                                                .size(14.0)
                                                .strong()
                                                .color(title_col),
                                        )
                                        .on_hover_text(item.full_path.display().to_string());

                                        if let Some(ref ver) = item.version {
                                            ui.label(
                                                RichText::new(format!("v{}", ver))
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(UI_BLUE_TEXT),
                                            );
                                        }
                                        if item.installed_locally && !is_active_blue {
                                            let (badge_text, bg, fg) = match item.install_relation {
                                                InstallRelation::CanUpgrade => (
                                                    match &item.installed_version {
                                                        Some(lv) => format!("可升级 (本机 v{})", lv),
                                                        None => "可升级".to_string(),
                                                    },
                                                    UI_BLUE_SOFT,
                                                    UI_BLUE_TEXT,
                                                ),
                                                InstallRelation::DowngradeRisk => (
                                                    match &item.installed_version {
                                                        Some(lv) => format!("⚠ 本机更新 v{}", lv),
                                                        None => "⚠ 降级风险".to_string(),
                                                    },
                                                    UI_CORAL_SOFT,
                                                    UI_CORAL_TEXT,
                                                ),
                                                InstallRelation::SameVersion => (
                                                    "本机已装同版".to_string(),
                                                    UI_CORAL_SOFT,
                                                    UI_CORAL_TEXT,
                                                ),
                                                _ => (
                                                    "本机已有".to_string(),
                                                    UI_CORAL_SOFT,
                                                    UI_CORAL_TEXT,
                                                ),
                                            };
                                            let tip = item
                                                .installed_source
                                                .as_deref()
                                                .unwrap_or("检测到本机已安装该软件");
                                            let badge_resp =
                                                egui::Frame::NONE
                                                    .fill(bg)
                                                    .corner_radius(CornerRadius::same(99))
                                                    .inner_margin(Margin::symmetric(8, 2))
                                                    .show(ui, |ui| {
                                                        ui.label(
                                                            RichText::new(badge_text)
                                                                .size(10.5)
                                                                .strong()
                                                                .color(fg),
                                                        );
                                                    })
                                                    .response;
                                            badge_resp.on_hover_text(format!("检测依据：{}", tip));
                                        }
                                    });

                                    ui.add_space(2.0);
                                    let meta_line = if item.category == "默认" {
                                        format!("{}  ·  {}", item.kind.label(), item.size_display())
                                    } else {
                                        format!(
                                            "{}  ·  {}  ·  {}",
                                            item.category,
                                            item.kind.label(),
                                            item.size_display()
                                        )
                                    };
                                    ui.label(
                                        RichText::new(meta_line)
                                            .size(11.5)
                                            .color(meta_col),
                                    );

                                    match &item.status {
                                        InstallStatus::Failed(err) => {
                                            ui.add_space(4.0);
                                            ui.label(
                                                RichText::new(format!("失败原因：{}", err))
                                                    .size(11.5)
                                                    .strong()
                                                    .color(UI_CORAL),
                                            );
                                        }
                                        InstallStatus::SuccessWithWarning(warn) => {
                                            ui.add_space(4.0);
                                            ui.label(
                                                RichText::new(format!("提示：{}", warn))
                                                    .size(11.5)
                                                    .color(UI_SLATE),
                                            );
                                        }
                                        _ => {}
                                    }
                                });

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        match &item.status {
                                            InstallStatus::Pending => {
                                                ui.label(
                                                    RichText::new("待安装")
                                                        .size(12.0)
                                                        .color(UI_MUTED),
                                                );
                                            }
                                            InstallStatus::Installing => {
                                                if let Some(ref handle) = self.worker {
                                                    if inline_coral_pill_btn(ui, "跳过")
                                                        .on_hover_text("仅跳过此项（注意：提权或 Windows Installer 服务进程可能无法强制中断）")
                                                        .clicked()
                                                    {
                                                        if let Ok(mut set) =
                                                            handle.skip_targets.lock()
                                                        {
                                                            set.insert(item.rel_path.clone());
                                                        }
                                                    }
                                                    ui.add_space(6.0);
                                                }
                                                soft_badge(ui, "安装中", UI_BLUE, UI_WHITE);
                                            }
                                            InstallStatus::Success => {
                                                soft_badge(ui, "已完成", UI_BLUE_SOFT, UI_BLUE_TEXT);
                                            }
                                            InstallStatus::SuccessRebootRequired => {
                                                soft_badge(ui, "需重启", UI_BLUE_SOFT, UI_BLUE_TEXT)
                                                    .on_hover_text("安装成功，安装器要求重启系统后生效 (3010/1641)");
                                            }
                                            InstallStatus::SuccessWithWarning(warn) => {
                                                soft_badge(ui, "已完成·待核实", UI_SURFACE_SUBTLE, UI_SLATE)
                                                    .on_hover_text(warn);
                                            }
                                            InstallStatus::Skipped => {
                                                soft_badge(ui, "已跳过", UI_CORAL_SOFT, UI_CORAL_TEXT);
                                            }
                                            InstallStatus::Failed(err) => {
                                                soft_badge(ui, "失败", UI_CORAL_SOFT, UI_CORAL_TEXT)
                                                    .on_hover_text(err);
                                            }
                                        }

                                        ui.add_space(12.0);

                                        // 固定 26px 纤细纯白圆角静默参数槽（杜绝被行高撑胖或禁用发灰发青）
                                        let slot_stroke = if is_active_blue {
                                            Stroke::new(1.0_f32, Color32::from_rgb(191, 219, 254))
                                        } else {
                                            Stroke::new(1.0_f32, UI_BORDER)
                                        };
                                        if is_busy {
                                            let (slot_rect, _) = ui.allocate_exact_size(
                                                Vec2::new(148.0, 26.0),
                                                egui::Sense::hover(),
                                            );
                                            ui.painter().rect_filled(
                                                slot_rect,
                                                CornerRadius::same(99),
                                                UI_WHITE,
                                            );
                                            ui.painter().rect_stroke(
                                                slot_rect,
                                                CornerRadius::same(99),
                                                slot_stroke,
                                                egui::StrokeKind::Inside,
                                            );
                                            let (disp, col) = if item.silent_args.trim().is_empty() {
                                                ("静默参数（留空=手动）", UI_MUTED)
                                            } else {
                                                (item.silent_args.as_str(), UI_INK)
                                            };
                                            let clipped = ui
                                                .painter()
                                                .with_clip_rect(slot_rect.shrink2(Vec2::new(10.0, 2.0)));
                                            clipped.text(
                                                egui::pos2(slot_rect.min.x + 11.0, slot_rect.center().y),
                                                egui::Align2::LEFT_CENTER,
                                                disp,
                                                egui::FontId::monospace(11.0),
                                                col,
                                            );
                                        } else {
                                            ui.allocate_ui_with_layout(
                                                Vec2::new(148.0, 26.0),
                                                egui::Layout::left_to_right(egui::Align::Center),
                                                |ui| {
                                                    egui::Frame::NONE
                                                        .fill(UI_WHITE)
                                                        .corner_radius(CornerRadius::same(99))
                                                        .stroke(slot_stroke)
                                                        .inner_margin(Margin::symmetric(10, 4))
                                                        .show(ui, |ui| {
                                                            ui.add(
                                                                egui::TextEdit::singleline(
                                                                    &mut item.silent_args,
                                                                )
                                                                .frame(false)
                                                                .text_color(UI_SLATE)
                                                                .hint_text(
                                                                    RichText::new(
                                                                        "静默参数（留空=手动）",
                                                                    )
                                                                    .color(UI_MUTED),
                                                                )
                                                                .font(egui::FontId::monospace(11.0))
                                                                .desired_width(126.0),
                                                            );
                                                        });
                                                },
                                            );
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

                    // 极淡行间呼吸缝隙与微弱底线（未选中且非蓝卡时）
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

    /// 底部播放器风格装机操作条：左目标盘信息 + 中皇室蓝按钮与极细进度时间轴 + 右报告与日志
    pub(super) fn render_install_bottom_bar(&mut self, ui: &mut egui::Ui) {
        let is_running = self.worker.is_some();
        let selected_count = self.items.iter().filter(|i| i.selected).count();

        let est_needed: u64 = self
            .items
            .iter()
            .filter(|i| i.selected)
            .map(|i| i.size_bytes.saturating_mul(2))
            .sum();
        let disk_low = self
            .cached_disk_free
            .map(|avail| est_needed > 0 && avail < est_needed)
            .unwrap_or(false);

        ui.horizontal(|ui| {
            // 左侧：目标盘符与剩余空间（类似播放器左下角当前曲目+歌手）
            let mut pick_clicked = false;
            ui.add_enabled_ui(!is_running, |ui| {
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(178.0, 34.0), egui::Sense::click());
                if resp.hovered() {
                    ui.painter()
                        .rect_filled(rect, CornerRadius::same(8), UI_SURFACE_SUBTLE);
                }
                let clipped = ui.painter().with_clip_rect(rect.shrink2(Vec2::new(4.0, 0.0)));
                let dot_col = if disk_low { UI_CORAL } else { UI_BLUE };
                clipped.circle_filled(
                    egui::pos2(rect.min.x + 10.0, rect.center().y),
                    4.0,
                    dot_col,
                );
                clipped.text(
                    egui::pos2(rect.min.x + 22.0, rect.min.y + 9.0),
                    egui::Align2::LEFT_CENTER,
                    &self.install_dir,
                    egui::FontId::proportional(12.5),
                    UI_INK,
                );
                let sub = match self.cached_disk_free {
                    Some(avail) if disk_low => format!(
                        "空间紧张 · 剩 {}",
                        crate::model::format_bytes_human(avail)
                    ),
                    Some(avail) => format!("剩余 {}", crate::model::format_bytes_human(avail)),
                    None => "点击更换安装位置".to_string(),
                };
                clipped.text(
                    egui::pos2(rect.min.x + 22.0, rect.min.y + 25.0),
                    egui::Align2::LEFT_CENTER,
                    sub,
                    egui::FontId::proportional(11.0),
                    if disk_low { UI_CORAL } else { UI_MUTED },
                );
                if resp
                    .on_hover_text("点击切换软件默认安装目录")
                    .clicked()
                {
                    pick_clicked = true;
                }
            });
            if pick_clicked {
                self.pick_install_dir();
            }

            ui.add_space(12.0);

            // 中间：皇室蓝蓝光浮起主按钮 + 播放器风格极细时间轴进度条
            if !is_running {
                let enabled = selected_count > 0 && !self.is_busy();
                if royal_primary_btn(
                    ui,
                    &format!("一键安装 ({})", selected_count),
                    enabled,
                )
                .clicked()
                {
                    self.start_install();
                }
            } else if let Some(handle) = &self.worker {
                if subtle_border_btn(ui, "跳过安装器")
                    .on_hover_text("跳过当前 EXE/MSI 安装程序（直接子进程树将自动回收；注意：提权或 Windows Installer 服务进程可能无法强制中断）")
                    .clicked()
                {
                    handle.skip_gen.fetch_add(1, Ordering::SeqCst);
                }
                if danger_btn(ui, "停止")
                    .on_hover_text("停止队列并回收当前直接子进程树（注意：提权或 Windows Installer 服务进程可能无法强制中断）")
                    .clicked()
                {
                    handle.stop_all.store(true, Ordering::SeqCst);
                }
            }

            ui.add_space(16.0);

            let progress = if self.total_to_install > 0 {
                self.completed_count as f32 / self.total_to_install as f32
            } else {
                0.0
            };
            let active_now = self
                .items
                .iter()
                .filter(|i| matches!(i.status, InstallStatus::Installing))
                .count();
            let text = if is_running && self.total_to_install > 0 {
                if active_now > 1 {
                    format!(
                        "并行 {} 项  ·  {} / {}",
                        active_now, self.completed_count, self.total_to_install
                    )
                } else {
                    format!("{} / {}", self.completed_count, self.total_to_install)
                }
            } else if self.total_to_install > 0 {
                format!("已完成 {} / {}", self.completed_count, self.total_to_install)
            } else {
                format!("共 {} 项  ·  已选 {} 项", self.items.len(), selected_count)
            };

            let bar_w = (ui.available_width() - 175.0).max(120.0);
            player_progress_bar(ui, progress, bar_w, &text, is_running);

            // 右侧：报告与日志开关
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let t = if self.show_logs { "收起日志" } else { "日志" };
                if subtle_text_btn(ui, t).clicked() {
                    self.show_logs = !self.show_logs;
                }
                if let Some(ref rp) = self.last_report_path {
                    if subtle_text_btn(ui, "排查报告")
                        .on_hover_text(format!("打开独立排查报告: {}", rp.display()))
                        .clicked()
                    {
                        let _ = Command::new(crate::model::win_system_exe(r"System32\notepad.exe"))
                            .arg(rp)
                            .spawn();
                    }
                }
                if self.show_logs && subtle_text_btn(ui, "清空").clicked() {
                    self.logs.clear();
                }
            });
        });
    }
}
