use std::collections::HashSet;
use std::path::PathBuf;

use eframe::egui::{self, RichText};
use egui_extras::{Column, TableBuilder};

use crate::app::ToastKind;
use crate::config::{AppConfig, MergeFormat};
use crate::merge::{self, CandidateFile, MergeOptions, MergeOutput};
use crate::theme;
use crate::util;
use crate::widgets;

use super::{
    job_cancel, job_start, job_take, job_view, pick_folder, progress_row, section_card, stat_row,
    toggle_chip, Job, TabEnv,
};

pub struct MergeTab {
    job: Job<MergeOutput>,
    output: Option<MergeOutput>,
    preview: String,
    show_all_skipped: bool,
    /// 扫描得到的候选文件清单（仅元数据）。
    candidates: Vec<CandidateFile>,
    /// 被勾选的候选文件相对路径集合。
    selected: HashSet<String>,
    /// 当前显示的扩展名类型（类型筛选）；关闭某类型会同时取消其勾选。
    active_exts: HashSet<String>,
    /// 列表筛选关键字（按文件名/路径过滤显示，不影响勾选）。
    filter_text: String,
    /// 最近一次扫描的目录，用于判断是否需要重新扫描。
    scanned_dir: String,
}

impl MergeTab {
    pub fn new(_config: &AppConfig) -> Self {
        Self {
            job: super::new_job(),
            output: None,
            preview: String::new(),
            show_all_skipped: false,
            candidates: Vec::new(),
            selected: HashSet::new(),
            active_exts: HashSet::new(),
            filter_text: String::new(),
            scanned_dir: String::new(),
        }
    }

    fn options(env: &TabEnv) -> MergeOptions {
        let settings = &env.config.merge;
        MergeOptions {
            dir: PathBuf::from(settings.dir.trim()),
            extensions: merge::parse_list(&settings.extensions),
            excludes: merge::parse_list(&settings.excludes),
            format: settings.format,
            include_tree: settings.include_tree,
            include_headers: settings.include_headers,
            include_line_numbers: settings.include_line_numbers,
            max_file_kb: settings.max_file_kb,
        }
    }

    /// 扫描目录，生成候选清单，默认勾选所有非二进制文件。
    fn scan(&mut self, env: &mut TabEnv) {        let opts = Self::options(env);
        let dir = opts.dir.display().to_string();
        let result = match merge::scan(&opts) {
            Ok(files) => files,
            Err(error) => {
                env.toast(error, ToastKind::Warn);
                return;
            }
        };
        if result.is_empty() {
            self.candidates.clear();
            self.selected.clear();
            env.toast("目录中没有匹配扩展名的文件，请检查扩展名与排除规则", ToastKind::Warn);
            return;
        }
        let mut selected = HashSet::new();
        let mut active_exts = HashSet::new();
        let mut binary_count = 0usize;
        for c in &result {
            active_exts.insert(c.ext.clone());
            // 默认全部勾选；疑似二进制的“没用的东西”默认不勾选，避免混进文本。
            if c.binary {
                binary_count += 1;
            } else {
                selected.insert(c.rel.clone());
            }
        }
        self.candidates = result;
        self.selected = selected;
        self.active_exts = active_exts;
        self.scanned_dir = dir.clone();
        env.config.merge.dir = dir;
        env.mark_dirty();
        self.output = None;
        self.preview.clear();
        if binary_count > 0 {
            env.toast(
                format!("已扫描 {} 个文件，已自动排除 {} 个疑似二进制文件", self.candidates.len(), binary_count),
                ToastKind::Info,
            );
        } else {
            env.toast(format!("已扫描 {} 个文件，默认全部勾选", self.candidates.len()), ToastKind::Info);
        }
    }

    /// 目录有效且与上次扫描不同时，自动扫描生成清单（用于选择目录后即时出列表）。
    fn auto_scan(&mut self, env: &mut TabEnv) {
        let dir = std::path::PathBuf::from(env.config.merge.dir.trim());
        if !dir.is_dir() {
            return;
        }
        if dir.display().to_string() == self.scanned_dir {
            return;
        }
        self.scan(env);
    }

    /// 开关某扩展名类型：关闭即从清单与合并中移除，开启即显示并默认勾选（跳过疑似二进制）。
    fn toggle_type_filter(&mut self, ext: &str) {
        if self.active_exts.contains(ext) {
            self.active_exts.remove(ext);
            for c in &self.candidates {
                if c.ext == ext {
                    self.selected.remove(&c.rel);
                }
            }
        } else {
            self.active_exts.insert(ext.to_string());
            for c in &self.candidates {
                if c.ext == ext && !c.binary {
                    self.selected.insert(c.rel.clone());
                }
            }
        }
    }

    fn distinct_types(&self) -> Vec<(String, usize, usize)> {
        let mut map: std::collections::BTreeMap<String, (usize, usize)> = std::collections::BTreeMap::new();
        for c in &self.candidates {
            let entry = map.entry(c.ext.clone()).or_insert((0, 0));
            entry.0 += 1;
            if self.selected.contains(&c.rel) {
                entry.1 += 1;
            }
        }
        map.into_iter().map(|(ext, (total, sel))| (ext, total, sel)).collect()
    }

    fn run_merge(&mut self, ctx: &egui::Context, env: &mut TabEnv) {
        let opts = Self::options(env);
        if self.selected.is_empty() {
            env.toast("请至少勾选一个文件再合并", ToastKind::Warn);
            return;
        }
        let candidates = self.candidates.clone();
        let selected = self.selected.clone();
        env.config.merge.dir = opts.dir.display().to_string();
        env.mark_dirty();
        self.output = None;
        self.preview.clear();
        job_start(&self.job, ctx, move |cancel, sink| {
            sink.set("读取选中文件", 0, 0, String::new());
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("已取消".into());
            }
            let mut output = merge::merge_selected(&opts, &candidates, &selected);
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("已取消".into());
            }
            if output.files == 0 {
                return Err("选中的文件都无法读取（可能都是二进制或超大文件）".into());
            }
            output.text.reserve(0);
            Ok(output)
        });
    }

    fn save_output(&mut self, env: &mut TabEnv) {
        let Some(output) = &self.output else {
            return;
        };
        let (name, filter_name, extensions) = match env.config.merge.format {
            MergeFormat::Markdown => ("merged.md", "Markdown", vec!["md"]),
            MergeFormat::Plain => ("merged.txt", "文本文件", vec!["txt"]),
        };
        let Some(path) = super::save_file(name, filter_name, &extensions) else {
            return;
        };
        match merge::save(&path, &output.text) {
            Ok(()) => {
                env.toast(format!("合并文档已保存到 {}", path.display()), ToastKind::Success);
                env.set_status(format!("代码合并 · 已保存 {}", path.display()));
            }
            Err(error) => env.toast(format!("保存失败: {error}"), ToastKind::Error),
        }
    }

    fn draw_options(&mut self, ui: &mut egui::Ui, env: &mut TabEnv) {
        section_card(
            ui,
            "代码目录",
            Some("递归收集文本文件，跳过二进制与超大文件；默认排除 node_modules / target / .git"),
            |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("目录").size(11.5).color(theme::dim(ui)));
                    let width = (ui.available_width() - 100.0).max(200.0);
                    let dir_response = ui
                        .add_sized(
                            [width, 28.0],
                            egui::TextEdit::singleline(&mut env.config.merge.dir)
                                .hint_text("例如 E:\\Projects\\my-app")
                                .margin(egui::Vec2::new(9.0, 5.0)),
                        );
                    if dir_response.changed() {
                        env.mark_dirty();
                    }
                    // 目录输入完成（失焦）且路径有效时，自动扫描生成清单。
                    if dir_response.lost_focus() {
                        self.auto_scan(env);
                    }
                    if widgets::ghost_button(ui, Some(widgets::ToolIcon::Folder), "浏览").clicked() {
                        if let Some(path) = pick_folder() {
                            env.config.merge.dir = path.display().to_string();
                            env.mark_dirty();
                            // 通过浏览选择目录后，立即扫描生成清单。
                            self.auto_scan(env);
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("扩展名").size(11.5).color(theme::dim(ui)));
                    let width = (ui.available_width() - 90.0).max(160.0);
                    if ui
                        .add_sized(
                            [width, 26.0],
                            egui::TextEdit::singleline(&mut env.config.merge.extensions)
                                .hint_text("rs,py,md")
                                .margin(egui::Vec2::new(9.0, 5.0)),
                        )
                        .changed()
                    {
                        env.mark_dirty();
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("排除目录").size(11.5).color(theme::dim(ui)));
                    let width = (ui.available_width() - 90.0).max(160.0);
                    if ui
                        .add_sized(
                            [width, 26.0],
                            egui::TextEdit::singleline(&mut env.config.merge.excludes)
                                .hint_text("node_modules,target,.git")
                                .margin(egui::Vec2::new(9.0, 5.0)),
                        )
                        .changed()
                    {
                        env.mark_dirty();
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if widgets::primary_button(ui, Some(widgets::ToolIcon::Search), "扫描目录生成清单").clicked() {
                        self.scan(env);
                    }
                    super::small_muted(ui, "扫描后列出全部文件，默认勾选，按需取消后再合并");
                });
            },
        );
        ui.add_space(8.0);
        section_card(ui, "输出格式", None, |ui| {
            ui.horizontal_wrapped(|ui| {
                for format in [MergeFormat::Markdown, MergeFormat::Plain] {
                    if toggle_chip(ui, env.config.merge.format == format, format.label()) {
                        env.config.merge.format = format;
                        env.mark_dirty();
                    }
                }
                ui.add_space(8.0);
                if toggle_chip(ui, env.config.merge.include_tree, "目录树") {
                    env.config.merge.include_tree = !env.config.merge.include_tree;
                    env.mark_dirty();
                }
                if toggle_chip(ui, env.config.merge.include_headers, "文件标题") {
                    env.config.merge.include_headers = !env.config.merge.include_headers;
                    env.mark_dirty();
                }
                if toggle_chip(ui, env.config.merge.include_line_numbers, "行号") {
                    env.config.merge.include_line_numbers = !env.config.merge.include_line_numbers;
                    env.mark_dirty();
                }
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new("单文件上限").size(11.5).color(theme::dim(ui)));
                ui.add(egui::DragValue::new(&mut env.config.merge.max_file_kb).range(1..=102_400).suffix(" KB"));
                super::small_muted(ui, "超过上限的文件会被跳过，避免生成过大的合并文档");
            });
        });
        ui.add_space(8.0);
        progress_row(ui, &self.job);
    }

    fn draw_candidates(&mut self, ui: &mut egui::Ui, env: &mut TabEnv) {
        let total = self.candidates.len();
        let binary_total = self.candidates.iter().filter(|c| c.binary).count();
        let visible_types = self.active_exts.len();
        stat_row(
            ui,
            &[
                ("候选文件", total.to_string(), theme::ACCENT),
                ("已勾选", self.selected.len().to_string(), theme::BLUE),
                ("显示类型", visible_types.to_string(), theme::SUCCESS),
                ("疑似二进制", binary_total.to_string(), theme::WARN),
            ],
        );
        ui.add_space(8.0);
        section_card(ui, "文件清单", Some("默认全部勾选；按类型筛选或逐条取消，确定后再合并"), |ui| {
            // 工具行：全选 / 清空 + 按扩展名类型筛选（关闭即从清单与合并中移除）
            ui.horizontal_wrapped(|ui| {
                if widgets::ghost_button(ui, None, "全选").clicked() {
                    for c in &self.candidates {
                        if self.active_exts.contains(&c.ext) && !c.binary {
                            self.selected.insert(c.rel.clone());
                        }
                    }
                }
                if widgets::ghost_button(ui, None, "清空").clicked() {
                    self.selected.clear();
                }
                ui.separator();
                for (ext, _total_t, sel_t) in self.distinct_types() {
                    let label = if ext.is_empty() { "无扩展名".to_string() } else { ext.clone() };
                    let active = self.active_exts.contains(&ext);
                    let text = format!(".{label} ({sel_t})");
                    if toggle_chip(ui, active, &text) {
                        self.toggle_type_filter(&ext);
                    }
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("文件名筛选").size(11.5).color(theme::dim(ui)));
                let width = (ui.available_width() - 130.0).max(160.0);
                ui.add_sized(
                    [width, 26.0],
                    egui::TextEdit::singleline(&mut self.filter_text)
                        .hint_text("模糊匹配文件名/路径，留空表示全部")
                        .margin(egui::Vec2::new(9.0, 5.0)),
                );
            });
            ui.add_space(6.0);

            // 计算当前可见行（受类型筛选 + 文件名筛选约束）
            let filter = self.filter_text.trim().to_lowercase();
            let visible: Vec<usize> = self
                .candidates
                .iter()
                .enumerate()
                .filter(|(_, c)| self.active_exts.contains(&c.ext))
                .filter(|(_, c)| filter.is_empty() || c.rel.to_lowercase().contains(&filter))
                .map(|(i, _)| i)
                .collect();
            let mut states: Vec<bool> = visible
                .iter()
                .map(|&i| self.selected.contains(&self.candidates[i].rel))
                .collect();

            {
                let candidates = &self.candidates;
                TableBuilder::new(ui)
                    .striped(true)
                    .sense(egui::Sense::click())
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::initial(34.0).at_least(30.0))
                    .column(Column::initial(190.0).at_least(120.0).clip(true))
                    .column(Column::initial(58.0).clip(true))
                    .column(Column::initial(74.0).at_least(60.0).clip(true))
                    .column(Column::initial(120.0).at_least(90.0).clip(true))
                    .column(Column::remainder().at_least(150.0).clip(true))
                    .max_scroll_height(super::table_height(420.0))
                    .header(24.0, |mut header| {
                        for title in ["", "名称", "类型", "大小", "修改时间", "路径"] {
                            header.col(|ui| {
                                ui.label(RichText::new(title).size(11.0).strong().color(theme::dim(ui)));
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(24.0, visible.len(), |mut row| {
                            let k = row.index();
                            let idx = visible[k];
                            let c = &candidates[idx];
                            row.col(|ui| {
                                ui.checkbox(&mut states[k], "");
                            });
                            let (name, parent) = split_rel(&c.rel);
                            row.col(|ui| {
                                let label = ui
                                    .add(egui::Label::new(RichText::new(name).size(11.0)).sense(egui::Sense::click()))
                                    .on_hover_text(&c.rel);
                                if c.binary {
                                    widgets::pill(ui, "二进制", theme::WARN);
                                }
                                super::path_actions(label, &c.path);
                            });
                            row.col(|ui| {
                                let ext = if c.ext.is_empty() { "—" } else { c.ext.as_str() };
                                ui.label(RichText::new(ext).size(10.5).color(theme::dim(ui)));
                            });
                            row.col(|ui| {
                                ui.label(RichText::new(util::format_size(c.size)).size(10.5).color(theme::dim(ui)));
                            });
                            row.col(|ui| {
                                let modified = c.modified.map(util::format_time).unwrap_or_else(|| "—".into());
                                ui.label(RichText::new(modified).size(10.5).color(theme::dim(ui)));
                            });
                            row.col(|ui| {
                                let parent = if parent.is_empty() { "—".to_string() } else { parent.to_string() };
                                ui.label(RichText::new(super::truncate_path(&parent, 70)).size(10.5).color(theme::dim(ui)))
                                    .on_hover_text(&c.rel);
                            });
                        });
                    });
            }

            // 回写本轮勾选变化
            for (k, &idx) in visible.iter().enumerate() {
                let rel = &self.candidates[idx].rel;
                if states[k] {
                    self.selected.insert(rel.clone());
                } else {
                    self.selected.remove(rel);
                }
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let (running, _, _, _) = job_view(&self.job);
                if running {
                    if widgets::ghost_button(ui, Some(widgets::ToolIcon::Stop), "取消").clicked() {
                        job_cancel(&self.job);
                    }
                } else if widgets::primary_button(
                    ui,
                    Some(widgets::ToolIcon::Layers),
                    &format!("确定合并选中的 {} 个文件", self.selected.len()),
                )
                .clicked()
                {
                    self.run_merge(ui.ctx(), env);
                }
                super::small_muted(ui, "仅合并已勾选文件；二进制与超大文件不会进入文本");
            });
        });
        ui.add_space(8.0);
    }

    fn draw_output(&mut self, ui: &mut egui::Ui, env: &mut TabEnv) {
        let Some(output) = &self.output else {
            return;
        };
        stat_row(
            ui,
            &[
                ("合并文件", output.files.to_string(), theme::ACCENT),
                ("总行数", output.lines.to_string(), theme::BLUE),
                ("文档体积", util::format_size(output.bytes), theme::SUCCESS),
                ("跳过", output.skipped.len().to_string(), theme::WARN),
            ],
        );
        ui.add_space(8.0);
        let mut save_clicked = false;
        section_card(ui, "合并结果", Some("预览截取前 400 行，保存时输出完整内容"), |ui| {
            ui.horizontal(|ui| {
                if widgets::primary_button(ui, Some(widgets::ToolIcon::Export), "保存文档").clicked() {
                    save_clicked = true;
                }
                if widgets::ghost_button(ui, Some(widgets::ToolIcon::Copies), "复制全文").clicked() {
                    ui.ctx().copy_text(output.text.clone());
                    env.toast("合并文档已复制到剪贴板", ToastKind::Success);
                }
                if !output.errors.is_empty() {
                    widgets::pill(ui, format!("读取错误 {}", output.errors.len()), theme::DANGER);
                }
            });
            if !output.skipped.is_empty() {
                ui.add_space(3.0);
                let show = if self.show_all_skipped { output.skipped.len() } else { output.skipped.len().min(6) };
                for skipped in output.skipped.iter().take(show) {
                    ui.label(
                        RichText::new(format!("跳过 {} · {}", skipped.rel, skipped.reason))
                            .size(10.5)
                            .color(theme::WARN),
                    );
                }
                if output.skipped.len() > show {
                    if ui.small_button(format!("展开其余 {} 项", output.skipped.len() - show)).clicked() {
                        self.show_all_skipped = true;
                    }
                }
            }
            if !output.errors.is_empty() {
                for error in output.errors.iter().take(3) {
                    ui.label(RichText::new(error).size(10.5).color(theme::DANGER));
                }
            }
            ui.add_space(4.0);
            let mut preview = self.preview.clone();
            egui::ScrollArea::vertical()
                .id_salt("merge_preview")
                .max_height(420.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut preview)
                            .font(egui::TextStyle::Monospace)
                            .desired_width(f32::INFINITY)
                            .interactive(false),
                    );
                });
        });
        if save_clicked {
            self.save_output(env);
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, env: &mut TabEnv) {
        if let Some(output) = job_take(&self.job) {
            self.preview = build_preview(&output.text, 400);
            env.toast(
                format!("合并完成 · {} 个文件 · {} 行", output.files, output.lines),
                ToastKind::Success,
            );
            env.set_status(format!(
                "代码合并 · {} 个文件 / {} 行 / {}",
                output.files,
                output.lines,
                util::format_size(output.bytes)
            ));
            self.output = Some(output);
        }
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let extension_count = merge::parse_list(&env.config.merge.extensions).len();
                stat_row(
                    ui,
                    &[
                        ("输出格式", env.config.merge.format.label().into(), theme::ACCENT),
                        ("扩展名数量", extension_count.to_string(), theme::BLUE),
                        ("体积上限", format!("{} KB", env.config.merge.max_file_kb), theme::SUCCESS),
                        ("结构目录树", if env.config.merge.include_tree { "包含" } else { "不包含" }.into(), theme::TEXT_DIM),
                    ],
                );
                ui.add_space(10.0);
                self.draw_options(ui, env);
                if !self.candidates.is_empty() {
                    ui.add_space(8.0);
                    self.draw_candidates(ui, env);
                } else {
                    ui.add_space(8.0);
                    section_card(ui, "使用提示", None, |ui| {
                        widgets::empty_state(
                            ui,
                            widgets::ToolIcon::Layers,
                            "选择目录后自动列出文件",
                            "选择（或手动输入）代码目录后，会自动扫描并列出目录内所有文本文件，默认全部勾选；可按类型批量取消或逐条筛选，确认后再生成合并文档，避免把无用内容混进文本。",
                        );
                    });
                }
                if self.output.is_some() {
                    ui.add_space(8.0);
                    self.draw_output(ui, env);
                }
            });
    }
}

/// 相对路径拆成 (文件名, 父目录)，无子目录时父目录为空。
fn split_rel(rel: &str) -> (&str, &str) {
    match rel.rsplit_once('/') {
        Some((parent, name)) => (name, parent),
        None => (rel, ""),
    }
}

fn build_preview(text: &str, max_lines: usize) -> String {
    let mut out = String::new();
    for (index, line) in text.lines().enumerate() {
        if index >= max_lines {
            out.push_str("\n… 预览已截断，保存后可查看完整内容");
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}
