use std::{cmp::Ordering, ops::Range, path::Path, sync::Arc};

use bridge::{
    handle::BackendHandle,
    instance::InstanceID,
    message::{
        ExportCurseforgeOptions, ExportFormat, ExportModrinthOptions, ExportOptions, ExportableFile, MessageToBackend,
    },
    modal_action::ModalAction,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Disableable, Icon, IndexPath, Sizable, StyledExt, WindowExt,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputState, NumberInput, Textarea, TextareaState},
    scroll::ScrollableElement,
    select::{Select, SelectEvent, SelectState},
    spinner::Spinner,
    v_flex,
};
use rustc_hash::FxHashSet;

use crate::{icon::PandoraIcon, labelled, modals::generic};

const ROW_HEIGHT: Pixels = px(32.0);

struct ExportEntry {
    path: SharedString,
    name: SharedString,
    depth: usize,
    is_folder: bool,
    files: Range<usize>,
}

struct ExportInstanceModalState {
    instance_id: InstanceID,
    instance_name: SharedString,
    backend_handle: BackendHandle,
    format: ExportFormat,
    format_options: Vec<SharedString>,
    format_select_state: Entity<SelectState<Vec<SharedString>>>,

    files: Option<Vec<ExportableFile>>,
    entries: Vec<ExportEntry>,
    expanded: FxHashSet<SharedString>,
    sort_descending: bool,
    scroll_handle: UniformListScrollHandle,
    _get_files_task: Task<()>,

    name_input: Entity<InputState>,
    version_input: Entity<InputState>,

    modrinth_summary_input: Entity<TextareaState>,

    curseforge_author_input: Entity<InputState>,
    curseforge_recommended_ram_enabled: bool,
    curseforge_recommended_ram_input: Entity<InputState>,
}

impl ExportInstanceModalState {
    pub fn new(
        instance_id: InstanceID,
        instance_name: SharedString,
        backend_handle: BackendHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let format_options = vec![
            SharedString::new_static(t::instance::export::format::zip()),
            SharedString::new_static(t::instance::export::format::modrinth()),
            SharedString::new_static(t::instance::export::format::curseforge()),
        ];
        let format_select_state = cx.new(|cx| {
            let mut state = SelectState::new(format_options.clone(), None, window, cx);
            state.set_selected_index(Some(IndexPath::new(0)), window, cx);
            state
        });
        cx.subscribe(&format_select_state, Self::on_format_selected).detach();

        let version_input = cx.new(|cx| InputState::new(window, cx).placeholder("1.0.0"));
        let name_input = cx.new(|cx| InputState::new(window, cx).default_value(instance_name.clone()));

        let modrinth_summary_input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 4));

        let curseforge_author_input = cx.new(|cx| InputState::new(window, cx));
        let curseforge_recommended_ram_input = cx.new(|cx| InputState::new(window, cx).default_value("4096"));

        let (send, recv) = tokio::sync::oneshot::channel();
        let _get_files_task = cx.spawn(async move |this, cx| {
            let files = recv.await.unwrap_or_default();
            _ = this.update(cx, |this, cx| {
                this.files = Some(files);
                this.sort_files();
                cx.notify();
            });
        });
        backend_handle.send(MessageToBackend::GetExportableFiles {
            id: instance_id,
            channel: send,
        });

        Self {
            instance_id,
            instance_name,
            backend_handle,
            format: ExportFormat::Zip,
            format_options,
            format_select_state,

            files: None,
            entries: Vec::new(),
            expanded: FxHashSet::default(),
            sort_descending: false,
            scroll_handle: UniformListScrollHandle::new(),
            _get_files_task,

            name_input,
            version_input,

            modrinth_summary_input,

            curseforge_author_input,
            curseforge_recommended_ram_enabled: false,
            curseforge_recommended_ram_input,
        }
    }

    fn on_format_selected(
        &mut self,
        _state: Entity<SelectState<Vec<SharedString>>>,
        event: &SelectEvent<Vec<SharedString>>,
        cx: &mut Context<Self>,
    ) {
        let SelectEvent::Confirm(value) = event;
        let Some(value) = value else {
            return;
        };
        if let Some(index) = self.format_options.iter().position(|opt| opt == value) {
            self.format = match index {
                0 => ExportFormat::Zip,
                1 => ExportFormat::Modrinth,
                2 => ExportFormat::Curseforge,
                _ => ExportFormat::Zip,
            };
            cx.notify();
        }
    }

    fn build_options(&self, cx: &mut App) -> ExportOptions {
        let modrinth_summary = self.modrinth_summary_input.read(cx).value();
        let modrinth_summary = if modrinth_summary.trim_ascii().is_empty() {
            None
        } else {
            Some(Arc::<str>::from(modrinth_summary.as_str()))
        };

        let curseforge_author = self.curseforge_author_input.read(cx).value();
        let curseforge_author = if curseforge_author.trim_ascii().is_empty() {
            None
        } else {
            Some(Arc::<str>::from(curseforge_author.as_str()))
        };

        let recommended_ram = if self.curseforge_recommended_ram_enabled {
            self.curseforge_recommended_ram_input.read(cx).value().trim().parse::<u32>().ok()
        } else {
            None
        };

        let version = self.version_input.read(cx).value();
        let mut version = version.as_str().trim_ascii();
        if version.is_empty() {
            version = "1.0.0";
        }

        let name = self.name_input.read(cx).value();
        let name = name.as_str().trim_ascii();

        ExportOptions {
            files: self
                .files
                .iter()
                .flatten()
                .filter(|file| file.selected)
                .map(|file| file.path.clone())
                .collect(),
            modrinth: ExportModrinthOptions {
                name: name.into(),
                version: version.into(),
                summary: modrinth_summary,
            },
            curseforge: ExportCurseforgeOptions {
                name: name.into(),
                version: version.into(),
                author: curseforge_author,
                recommended_ram,
            },
        }
    }

    fn sort_files(&mut self) {
        let Some(files) = &mut self.files else {
            return;
        };
        files.sort_by(|a, b| compare_paths(a.path.as_str(), b.path.as_str(), self.sort_descending));
        self.entries = build_entries(files);
    }

    fn visible_entries(&self) -> Vec<usize> {
        let mut collapsed_until = 0;
        let mut visible = Vec::new();
        for (index, entry) in self.entries.iter().enumerate() {
            if entry.files.start < collapsed_until {
                continue;
            }
            if entry.is_folder && !self.expanded.contains(&entry.path) {
                collapsed_until = entry.files.end;
            }
            visible.push(index);
        }
        visible
    }

    fn render_checkbox(&self, id: impl Into<ElementId>, range: Range<usize>, cx: &mut Context<Self>) -> Div {
        let files = self.files.as_ref().map(|files| &files[range.clone()]).unwrap_or_default();
        let all = !files.is_empty() && files.iter().all(|file| file.selected);
        let partial = !all && files.iter().any(|file| file.selected);

        div()
            .relative()
            .flex_shrink_0()
            .child(Checkbox::new(id).checked(all).on_click(cx.listener(move |this, value, _, cx| {
                if let Some(files) = &mut this.files {
                    for file in &mut files[range.clone()] {
                        file.selected = *value;
                    }
                }
                cx.notify();
            })))
            .when(partial, |this| {
                this.child(Icon::new(PandoraIcon::Minus).absolute().top(px(2.0)).left(px(2.0)).size_3())
            })
    }

    fn render_entry(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let entry = &self.entries[index];
        let expanded = self.expanded.contains(&entry.path);
        let files = self.files.as_ref().map(|files| &files[entry.files.clone()]).unwrap_or_default();
        let modified = files.iter().map(|file| file.modified_unix_ms).max().unwrap_or_default();
        let size = if entry.is_folder {
            SharedString::default()
        } else {
            format_size(files.iter().map(|file| file.size_in_bytes).sum())
        };
        let icon = match (entry.is_folder, expanded) {
            (true, true) => PandoraIcon::FolderOpen,
            (true, false) => PandoraIcon::Folder,
            (false, _) => PandoraIcon::File,
        };

        h_flex()
            .w_full()
            .h(ROW_HEIGHT)
            .px_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(self.render_checkbox(("select", index), entry.files.clone(), cx))
            .child(
                h_flex()
                    .id(("entry", index))
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .gap_2()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .pl(px(entry.depth as f32 * 16.0))
                            .child(Icon::new(icon).size_4().flex_shrink_0())
                            .child(div().overflow_x_hidden().whitespace_nowrap().child(entry.name.clone())),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(div().w_20().child(size))
                            .child(div().w_40().child(format_modified(modified)))
                            .child(div().w_4().when(entry.is_folder, |this| {
                                this.child(
                                    Icon::new(if expanded {
                                        PandoraIcon::ChevronDown
                                    } else {
                                        PandoraIcon::ChevronRight
                                    })
                                    .size_4(),
                                )
                            })),
                    )
                    .when(entry.is_folder, |this| {
                        let path = entry.path.clone();
                        this.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                            if !this.expanded.remove(&path) {
                                this.expanded.insert(path.clone());
                            }
                            cx.notify();
                        }))
                    }),
            )
            .into_any_element()
    }

    fn render_files(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(files) = &self.files else {
            return h_flex().w_full().justify_center().p_4().child(Spinner::new()).into_any_element();
        };

        let visible = self.visible_entries();
        let max_list_height = window.viewport_size().height * 0.4;
        let list_height = (ROW_HEIGHT * visible.len() as f32).min(max_list_height);

        let header = h_flex()
            .h(ROW_HEIGHT)
            .px_3()
            .gap_2()
            .text_sm()
            .font_medium()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(self.render_checkbox("select-all", 0..files.len(), cx))
            .child(
                h_flex()
                    .id("sort-name")
                    .flex_1()
                    .gap_1()
                    .cursor_pointer()
                    .child(t::instance::export::name())
                    .child(
                        Icon::new(if self.sort_descending {
                            PandoraIcon::ChevronDown
                        } else {
                            PandoraIcon::ChevronUp
                        })
                        .size_4(),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.sort_descending = !this.sort_descending;
                        this.sort_files();
                        cx.notify();
                    })),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .child(div().w_20().child(t::instance::export::size()))
                    .child(div().w_40().child(t::instance::export::modified()))
                    .child(div().w_4()),
            );

        let list = uniform_list(
            "files",
            visible.len(),
            cx.processor(move |this, range: Range<usize>, _, cx| {
                visible[range].iter().map(|index| this.render_entry(*index, cx)).collect()
            }),
        )
        .track_scroll(&self.scroll_handle)
        .size_full();

        v_flex()
            .w_full()
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius_lg)
            .child(header)
            .child(div().w_full().h(list_height).child(list).vertical_scrollbar(&self.scroll_handle))
            .into_any_element()
    }

    pub fn render(
        &mut self,
        dialog: gpui_component::dialog::Dialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_component::dialog::Dialog {
        let format_group = Select::new(&self.format_select_state);

        let name_and_version = h_flex()
            .gap_2()
            .child(labelled(t::instance::export::name(), Input::new(&self.name_input)).flex_1())
            .child(labelled(t::instance::export::version(), Input::new(&self.version_input)).flex_1());

        let curseforge_options = v_flex()
            .gap_2()
            .child(labelled(t::instance::export::author(), Input::new(&self.curseforge_author_input)))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Checkbox::new("curseforge_ram")
                            .checked(self.curseforge_recommended_ram_enabled)
                            .label(t::instance::export::recommended_ram())
                            .on_click(cx.listener(|this, value, _, cx| {
                                this.curseforge_recommended_ram_enabled = *value;
                                cx.notify();
                            })),
                    )
                    .child(
                        NumberInput::new(&self.curseforge_recommended_ram_input)
                            .small()
                            .suffix(t::common::size::mib())
                            .disabled(!self.curseforge_recommended_ram_enabled),
                    ),
            );

        let content = v_flex()
            .gap_3()
            .child(labelled(t::instance::export::format::label(), format_group))
            .when(self.format != ExportFormat::Zip, |this| this.child(name_and_version))
            .when(self.format == ExportFormat::Modrinth, |this| {
                this.child(labelled(t::instance::export::summary(), Textarea::new(&self.modrinth_summary_input)))
            })
            .when(self.format == ExportFormat::Curseforge, |this| this.child(curseforge_options))
            .child(self.render_files(window, cx));

        dialog.title(t::instance::export::title()).width(px(680.0)).child(content).footer(
            h_flex()
                .gap_2()
                .child(
                    Button::new("cancel")
                        .label(t::common::cancel())
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(
                    Button::new("export")
                        .label(t::instance::export::action())
                        .success()
                        .disabled(self.files.is_none())
                        .on_click({
                            let instance_id = self.instance_id;
                            let instance_name = self.instance_name.clone();
                            let backend_handle = self.backend_handle.clone();
                            let format = self.format;
                            let state = cx.entity();
                            move |_, window, cx| {
                                let options = state.update(cx, |state, cx| state.build_options(cx));
                                window.close_dialog(cx);

                                let backend_handle = backend_handle.clone();
                                let format = format;
                                let instance_id = instance_id;
                                let instance_name = instance_name.clone();

                                let suggested = match format {
                                    ExportFormat::Zip => format!("{}.zip", instance_name),
                                    ExportFormat::Modrinth => format!("{}.mrpack", instance_name),
                                    ExportFormat::Curseforge => format!("{}.zip", instance_name),
                                };

                                let user_dirs = directories::UserDirs::new();
                                let directory = user_dirs
                                    .as_ref()
                                    .and_then(directories::UserDirs::desktop_dir)
                                    .unwrap_or(Path::new("."));

                                let receiver = cx.prompt_for_new_path(directory, Some(&suggested));
                                let modal_action = ModalAction::default();
                                generic::show_modal(
                                    window,
                                    cx,
                                    t::instance::export::progress().into(),
                                    t::instance::export::error().into(),
                                    modal_action.clone(),
                                );

                                cx.spawn(async move |_| {
                                    let Ok(Ok(Some(mut path))) = receiver.await else {
                                        modal_action.set_finished();
                                        return;
                                    };

                                    let extension = match format {
                                        ExportFormat::Zip => "zip",
                                        ExportFormat::Modrinth => "mrpack",
                                        ExportFormat::Curseforge => "zip",
                                    };
                                    if path.extension().is_none() {
                                        path.set_extension(extension);
                                    }

                                    backend_handle.send(MessageToBackend::ExportInstance {
                                        id: instance_id,
                                        format,
                                        options,
                                        output: path,
                                        modal_action,
                                    });
                                })
                                .detach();
                            }
                        }),
                ),
        )
    }
}

fn compare_paths(a: &str, b: &str, descending: bool) -> Ordering {
    let (a_name, a_rest) = a.split_once('/').map_or((a, None), |(name, rest)| (name, Some(rest)));
    let (b_name, b_rest) = b.split_once('/').map_or((b, None), |(name, rest)| (name, Some(rest)));

    if a_name == b_name
        && let (Some(a_rest), Some(b_rest)) = (a_rest, b_rest)
    {
        return compare_paths(a_rest, b_rest, descending);
    }

    let by_name = lexical_sort::natural_lexical_cmp(a_name, b_name).then_with(|| a_name.cmp(b_name));
    b_rest
        .is_some()
        .cmp(&a_rest.is_some())
        .then(if descending { by_name.reverse() } else { by_name })
}

// Expects sorted files, so that every folder covers a contiguous range
fn build_entries(files: &[ExportableFile]) -> Vec<ExportEntry> {
    let mut entries: Vec<ExportEntry> = Vec::new();
    let mut parents: Vec<usize> = Vec::new();

    for (index, file) in files.iter().enumerate() {
        let path = file.path.as_str();
        parents.retain(|parent| {
            path.strip_prefix(entries[*parent].path.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
        });

        let mut start = parents.last().map_or(0, |parent| entries[*parent].path.len() + 1);
        while let Some(length) = path[start..].find('/') {
            let end = start + length;
            parents.push(entries.len());
            entries.push(ExportEntry {
                path: SharedString::new(&path[..end]),
                name: SharedString::new(&path[start..end]),
                depth: parents.len() - 1,
                is_folder: true,
                files: index..index,
            });
            start = end + 1;
        }

        for parent in &parents {
            entries[*parent].files.end = index + 1;
        }
        entries.push(ExportEntry {
            path: SharedString::new(path),
            name: SharedString::new(&path[start..]),
            depth: parents.len(),
            is_folder: false,
            files: index..index + 1,
        });
    }

    entries
}

fn format_size(bytes: u64) -> SharedString {
    if bytes < 1024 {
        t::common::size::bytes(bytes).into()
    } else if bytes < 1024 * 1024 {
        format!("{:.1} {}", bytes as f64 / 1024.0, t::common::size::kib()).into()
    } else {
        format!("{:.1} {}", bytes as f64 / 1024.0 / 1024.0, t::common::size::mib()).into()
    }
}

fn format_modified(unix_ms: i64) -> SharedString {
    let Some(modified) = chrono::DateTime::from_timestamp_millis(unix_ms) else {
        return SharedString::default();
    };
    format!("{}", modified.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M")).into()
}

pub fn open_export_instance(
    instance_id: InstanceID,
    instance_name: SharedString,
    backend_handle: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let state = cx.new(|cx| ExportInstanceModalState::new(instance_id, instance_name, backend_handle, window, cx));

    window.open_dialog(cx, move |modal, window, cx| {
        cx.update_entity(&state, |state, cx| state.render(modal, window, cx))
    });
}
