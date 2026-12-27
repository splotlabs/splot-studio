// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, Model, SharedString, TimerMode, VecModel};
use studio_domain::job::SourceFacts;
use studio_domain::options::{
    EffectiveOption, FieldError, OptionDescriptor, OptionRequest, OptionValue,
};
use studio_domain::protocol::OptionsIdentity;

use crate::advanced::{self, Reset, common};
use crate::queue::{Item, ItemId};
use crate::render::model;
use crate::session::Session;
use crate::state::Intent;
use crate::workspace::Workspace;
use studio_ui::{Advanced, AdvancedOptionRow, AppWindow, CommonRow, FieldRow};

use super::{Controller, with};

const SETTLE: Duration = Duration::from_millis(180);

#[derive(PartialEq, Eq)]
struct Inputs {
    item: Option<ItemId>,
    request: OptionRequest,
    source: Option<SourceFacts>,
    engine: Option<OptionsIdentity>,
    locked: bool,
}

#[derive(Default)]
pub(super) struct Editor {
    inputs: Option<Inputs>,
    query: SharedString,
    modified: bool,
    expert: bool,
    selected: String,
    invalid: BTreeMap<(String, String), InvalidEdit>,
    pending_focus: Option<(String, String)>,
    engine_error: Option<FieldError>,
    /// The option and the field that the engine refused.
    refused: Option<(String, String)>,
    settings: Vec<SettingView>,
    settings_model: Rc<VecModel<CommonRow>>,
    rows: Vec<AdvancedOptionRow>,
    fields: Vec<FieldRow>,
    fields_key: String,
}

struct InvalidEdit {
    text: String,
    message: String,
    /// The value of the option that this text was to change.
    requested: Option<OptionValue>,
}

#[derive(Clone, PartialEq, Eq)]
struct SettingView {
    setting: common::Setting,
    error: String,
}

impl Controller {
    pub(super) fn wire_advanced(self: &Rc<Self>, window: &AppWindow) {
        window.on_advanced_open_changed({
            let ctl = Rc::downgrade(self);
            move |open| with(&ctl, |ctl| ctl.open_advanced(open))
        });
        window.on_advanced_search({
            let ctl = Rc::downgrade(self);
            move |query| with(&ctl, |ctl| ctl.view_advanced(|editor| editor.query = query))
        });
        window.on_advanced_modified({
            let ctl = Rc::downgrade(self);
            move |modified| {
                with(&ctl, |ctl| {
                    ctl.view_advanced(|editor| editor.modified = modified);
                });
            }
        });
        window.on_advanced_expert({
            let ctl = Rc::downgrade(self);
            move |expert| {
                with(&ctl, |ctl| {
                    ctl.view_advanced(|editor| editor.expert = expert);
                });
            }
        });
        window.on_advanced_select({
            let ctl = Rc::downgrade(self);
            move |key| {
                with(&ctl, |ctl| {
                    ctl.view_advanced(|editor| {
                        if editor.selected != key.as_str() {
                            editor.selected = key.to_string();
                        }
                    });
                });
            }
        });
        window.on_advanced_edit({
            let ctl = Rc::downgrade(self);
            move |id, text| {
                with(&ctl, |ctl| {
                    let key = ctl.advanced.borrow().selected.clone();
                    ctl.edit_advanced(&key, id.as_str(), text.as_str(), false);
                });
            }
        });
        let common = window.global::<Advanced>();
        common.set_settings(self.advanced.borrow().settings_model.clone().into());
        common.on_change({
            let ctl = Rc::downgrade(self);
            move |key, id, text| {
                with(&ctl, |ctl| {
                    ctl.edit_advanced(key.as_str(), id.as_str(), text.as_str(), true);
                });
            }
        });
        common.on_commit_draft({
            let ctl = Rc::downgrade(self);
            move |key, id, text| {
                with(&ctl, |ctl| {
                    ctl.edit_advanced(key.as_str(), id.as_str(), text.as_str(), false);
                });
            }
        });
        common.on_reset({
            let ctl = Rc::downgrade(self);
            move |key| with(&ctl, |ctl| ctl.reset_advanced(Reset::Field(key.as_str())))
        });
        window.on_advanced_reset({
            let ctl = Rc::downgrade(self);
            move |scope| with(&ctl, |ctl| ctl.reset_selected(scope.as_str()))
        });
        window.on_advanced_undo({
            let ctl = Rc::downgrade(self);
            move || with(&ctl, |ctl| ctl.dispatch(Intent::UndoOptions))
        });
        window.on_advanced_redo({
            let ctl = Rc::downgrade(self);
            move || with(&ctl, |ctl| ctl.dispatch(Intent::RedoOptions))
        });
    }

    fn open_advanced(self: &Rc<Self>, open: bool) {
        self.preset_files.invalidate();
        self.advanced_settle.stop();
        let mut editor = self.advanced.borrow_mut();
        editor.inputs = None;
        editor.engine_error = None;
        drop(editor);
        let outcome = self.session.borrow_mut().advanced_refresh(open);
        self.handle(outcome);
        self.view_advanced(|_| {});
    }

    fn view_advanced(self: &Rc<Self>, change: impl FnOnce(&mut Editor)) {
        let Ok(mut editor) = self.advanced.try_borrow_mut() else {
            return;
        };
        change(&mut editor);
        drop(editor);
        if let Some(window) = self.window.upgrade() {
            self.render_advanced(&window, &self.session.borrow());
        }
    }

    pub(super) fn render_advanced(self: &Rc<Self>, window: &AppWindow, session: &Session) {
        if !window.get_advanced_open() || session.state().workspace() != Workspace::Encode {
            self.preset_files.invalidate();
            return;
        }
        let state = session.state();
        let locked = state.settings_view().read_only;
        let request = state.visible_option_request();
        let item = state.selected();
        let inputs = Inputs {
            item: item.map(Item::id),
            request: request.clone(),
            source: item.and_then(Item::facts).cloned(),
            engine: state.capabilities().and_then(|cap| cap.options.clone()),
            locked,
        };
        let mut editor = self.advanced.borrow_mut();
        editor.drop_outdated(state.option_request());
        if editor.inputs.as_ref() != Some(&inputs) {
            self.preset_files.invalidate();
            let refresh = editor.inputs.is_some() && !locked;
            editor.inputs = Some(inputs);
            if refresh {
                let weak = Rc::downgrade(self);
                self.advanced_settle
                    .start(TimerMode::SingleShot, SETTLE, move || {
                        with(&weak, |ctl| {
                            let open = ctl.window.upgrade().is_some_and(|window| {
                                window.get_advanced_open()
                                    && ctl.session.borrow().state().workspace() == Workspace::Encode
                            });
                            let outcome = ctl.session.borrow_mut().advanced_refresh(open);
                            ctl.handle(outcome);
                            // Settings that came back need no answer.
                            ctl.view_advanced(|_| {});
                        });
                    });
            }
        }
        let catalog = session.advanced_catalog();
        window.set_advanced_preset_files_ready(
            !catalog.is_empty()
                && state
                    .capabilities()
                    .is_some_and(|cap| cap.options.is_some()),
        );
        let policy = if locked {
            item.and_then(Item::attempt)
                .map_or(&[][..], |attempt| &attempt.policy)
        } else {
            session.advanced_policy()
        };
        let error = (!locked).then(|| session.advanced_error()).flatten();
        editor.select_error(catalog, request, error);
        editor.render_settings(catalog, request, policy);
        let common = window.global::<Advanced>();
        common.set_total(i32::try_from(catalog.len()).unwrap_or(i32::MAX));
        if let Some((key, field)) = editor.pending_focus.clone() {
            // The option editor opens only for a field that the list lacks.
            let listed = editor.settings.iter().any(|view| {
                view.setting.option == key
                    && (view.setting.field.id == field || field == "value" && !view.setting.nested)
            });
            common.set_focus_option(if listed { key.as_str() } else { "" }.into());
            if !listed {
                editor.expert = true;
                window.set_advanced_expert_enabled(true);
            }
            editor.selected = key;
        }
        editor.render_rows(window, catalog, request, error.is_some());
        editor.render_detail(window, catalog, request, policy);
        let error_text = editor
            .invalid
            .iter()
            .find(|((key, _), _)| *key == editor.selected)
            .map(|(_, error)| error.message.clone())
            .or_else(|| error.map(|error| format!("{}. {}", error.field, error.message)));
        window.set_advanced_error(error_text.unwrap_or_default().into());
        window.set_advanced_status(
            if self.advanced_settle.running() || session.advanced_pending() {
                "Resolving settings…"
            } else if item.and_then(Item::facts).is_none() {
                "Add a source to resolve settings."
            } else {
                ""
            }
            .into(),
        );
        window.set_advanced_can_undo(!locked && state.can_undo_options());
        window.set_advanced_can_redo(!locked && state.can_redo_options());
        let focus = editor.focus_field();
        drop(editor);
        if let Some(field) = focus {
            window.invoke_focus_advanced_error(field.into());
        }
    }

    /// Applies an edit from the common settings (`common`) or the option editor.
    fn edit_advanced(self: &Rc<Self>, key: &str, id: &str, text: &str, common: bool) {
        let control = id.rsplit('/').next().unwrap_or(id);
        if (matches!(control, "@mode" | "@state" | "@frames" | "@add")
            || control.starts_with("@remove"))
            && let Some(window) = self.window.upgrade()
        {
            window.global::<Advanced>().invoke_flush();
        }
        let proposed = {
            let session = self.session.borrow();
            let state = session.state();
            if state.settings_view().read_only {
                return;
            }
            let catalog = session.advanced_catalog();
            let Some(descriptor) = selected(catalog, key) else {
                return;
            };
            let request = state.option_request();
            let policy = session.advanced_policy();
            if common {
                common::edit(catalog, request, policy, key, id, text)
            } else {
                advanced::edit(descriptor, request, policy, id, text)
            }
            .map(|request| {
                let detail = advanced::inspect(descriptor, &request, policy);
                (request, detail.fields)
            })
        };
        match proposed {
            Ok((request, fields)) => {
                let mut editor = self.advanced.borrow_mut();
                editor.invalid.remove(&(key.into(), id.into()));
                editor.reconcile_invalid(key, id, &fields, request.values.get(key));
                drop(editor);
                self.dispatch(Intent::ReplaceOptions(request));
                self.view_advanced(|_| {});
            }
            Err(message) => {
                let session = self.session.borrow();
                let requested = session.state().option_request().values.get(key).cloned();
                drop(session);
                self.view_advanced(|editor| {
                    editor.invalid.insert(
                        (key.into(), id.into()),
                        InvalidEdit {
                            text: text.into(),
                            message,
                            requested,
                        },
                    );
                });
            }
        }
    }

    fn reset_selected(self: &Rc<Self>, scope: &str) {
        let key = self.advanced.borrow().selected.clone();
        match scope {
            "all" => self.reset_advanced(Reset::All),
            "selected" => self.reset_advanced(Reset::Field(&key)),
            "group" => {
                let group = {
                    let session = self.session.borrow();
                    if let Some(descriptor) = selected(session.advanced_catalog(), &key) {
                        advanced::catalog::group(descriptor)
                    } else if session.state().option_request().values.contains_key(&key) {
                        "Unavailable"
                    } else {
                        return;
                    }
                };
                self.reset_advanced(Reset::Group(group));
            }
            _ => {}
        }
    }

    fn reset_advanced(self: &Rc<Self>, scope: Reset<'_>) {
        let proposed = {
            let session = self.session.borrow();
            let state = session.state();
            if state.settings_view().read_only {
                return;
            }
            let catalog = session.advanced_catalog();
            self.advanced
                .borrow_mut()
                .invalid
                .retain(|(key, _), _| !match scope {
                    Reset::All => true,
                    Reset::Field(field) => key == field,
                    Reset::Group(group) => selected(catalog, key)
                        .is_some_and(|descriptor| advanced::catalog::group(descriptor) == group),
                });
            advanced::reset(state.option_request(), catalog, scope)
        };
        self.dispatch(Intent::ReplaceOptions(proposed));
        self.view_advanced(|_| {});
        if let Some(window) = self.window.upgrade() {
            window.global::<Advanced>().invoke_drop_draft();
        }
    }

    pub(super) fn block_invalid_advanced(self: &Rc<Self>) -> bool {
        let Some(window) = self.window.upgrade() else {
            return false;
        };
        window.global::<Advanced>().invoke_flush();
        let mut editor = self.advanced.borrow_mut();
        editor.drop_outdated(self.session.borrow().state().option_request());
        let target = editor.invalid.keys().next().cloned();
        drop(editor);
        let Some(target) = target else {
            return false;
        };
        self.advanced.borrow_mut().pending_focus = Some(target);
        window.set_advanced_open(true);
        self.view_advanced(|_| {});
        true
    }

    /// Replaces the settings with those of a preset file. Undo reverts it.
    pub(super) fn import_preset(self: &Rc<Self>, request: OptionRequest) {
        self.advanced.borrow_mut().invalid.clear();
        self.dispatch(Intent::ReplaceOptions(request));
        self.view_advanced(|_| {});
        if let Some(window) = self.window.upgrade() {
            window.global::<Advanced>().invoke_drop_draft();
        }
    }
}

impl Editor {
    /// Drops each refused text whose option changed in another way since, such
    /// as a quality step that ends a bitrate mode. Its control can be gone.
    fn drop_outdated(&mut self, request: &OptionRequest) {
        self.invalid
            .retain(|(key, _), edit| edit.requested.as_ref() == request.values.get(key));
    }

    fn reconcile_invalid(
        &mut self,
        key: &str,
        action: &str,
        fields: &[advanced::fields::FieldRow],
        requested: Option<&OptionValue>,
    ) {
        self.invalid = std::mem::take(&mut self.invalid)
            .into_iter()
            .filter_map(|((option, field), mut draft)| {
                if option != key {
                    return Some(((option, field), draft));
                }
                draft.requested = requested.cloned();
                let field = reindex_draft(field, action)?;
                fields
                    .iter()
                    .any(|row| row.id == field && row.kind != "readonly")
                    .then_some(((option, field), draft))
            })
            .collect();
    }

    /// Updates the changed rows in place. The other rows keep their inputs, so
    /// the focus stays when a choice shows or hides the values below it.
    fn render_settings(
        &mut self,
        catalog: &[OptionDescriptor],
        request: &OptionRequest,
        policy: &[EffectiveOption],
    ) {
        let settings = common::settings(catalog, request, policy);
        let refused = |setting: &common::Setting| {
            let (key, field) = self.refused.as_ref()?;
            let error = self.engine_error.as_ref()?;
            let exact = settings
                .iter()
                .any(|s| s.option == key && s.field.id == *field);
            (setting.option == key
                && if exact {
                    setting.field.id == *field
                } else {
                    !setting.nested
                })
            .then(|| error.message.clone())
        };
        let views: Vec<SettingView> = settings
            .iter()
            .map(|setting| {
                let mut setting = setting.clone();
                let key = (setting.option.to_owned(), setting.field.id.clone());
                let error = match self.invalid.get(&key) {
                    Some(invalid) => {
                        setting.field.text.clone_from(&invalid.text);
                        invalid.message.clone()
                    }
                    None => refused(&setting).unwrap_or_default(),
                };
                SettingView { setting, error }
            })
            .collect();
        let same = |a: &SettingView, b: &SettingView| {
            a.setting.option == b.setting.option && a.setting.field.id == b.setting.field.id
        };
        let model = &self.settings_model;
        let mut shown = std::mem::take(&mut self.settings);
        for at in (0..shown.len()).rev() {
            if !views.iter().any(|view| same(view, &shown[at])) {
                shown.remove(at);
                model.remove(at);
            }
        }
        for (at, view) in views.iter().enumerate() {
            match shown.get(at) {
                Some(old) if old == view => {}
                Some(old) if same(old, view) => model.set_row_data(at, view.row()),
                _ => {
                    shown.insert(at, view.clone());
                    model.insert(at, view.row());
                }
            }
        }
        self.settings = views;
    }

    fn render_rows(
        &mut self,
        window: &AppWindow,
        catalog: &[OptionDescriptor],
        request: &OptionRequest,
        engine_error: bool,
    ) {
        let mut rows = advanced::options(
            catalog,
            request,
            self.query.as_str(),
            self.modified,
            self.expert,
        )
        .into_iter()
        .map(|row| AdvancedOptionRow {
            key: row.key.into(),
            label: row.title.into(),
            group: row.group.into(),
            modified: row.modified,
        })
        .collect::<Vec<_>>();
        if !rows.iter().any(|row| row.key == self.selected.as_str())
            && (self.pending_focus.is_some()
                || self.invalid.keys().any(|(key, _)| *key == self.selected)
                || engine_error)
        {
            if let Some(descriptor) = selected(catalog, &self.selected) {
                rows.insert(
                    0,
                    AdvancedOptionRow {
                        key: descriptor.key.as_str().into(),
                        label: advanced::catalog::title(descriptor).into(),
                        group: advanced::catalog::group(descriptor).into(),
                        modified: request.values.contains_key(&descriptor.key),
                    },
                );
            } else if request.values.contains_key(&self.selected) {
                rows.insert(
                    0,
                    AdvancedOptionRow {
                        key: self.selected.as_str().into(),
                        label: self.selected.as_str().into(),
                        group: "Unavailable".into(),
                        modified: true,
                    },
                );
            }
        }
        if !engine_error
            && self.pending_focus.is_none()
            && !rows.iter().any(|row| row.key == self.selected.as_str())
        {
            self.selected = rows
                .first()
                .map_or_else(String::new, |row| row.key.to_string());
        }
        if rows != self.rows {
            window.set_advanced_options(model(rows.clone()));
            self.rows = rows;
        }
    }

    fn render_detail(
        &mut self,
        window: &AppWindow,
        catalog: &[OptionDescriptor],
        request: &OptionRequest,
        policy: &[EffectiveOption],
    ) {
        let detail =
            selected(catalog, &self.selected).map(|d| advanced::inspect(d, request, policy));
        window.set_advanced_selected(self.selected.as_str().into());
        window.set_advanced_selected_visible(
            self.rows
                .iter()
                .any(|row| row.key == self.selected.as_str()),
        );
        let (label, help, effective, origin, screen, fields) = detail.map_or_else(
            || {
                if request.values.contains_key(&self.selected) {
                    return (
                        self.selected.clone(),
                        "This encoder cannot use this saved option. Reset the option to remove it."
                            .into(),
                        String::new(),
                        String::new(),
                        String::new(),
                        Vec::new(),
                    );
                }
                Default::default()
            },
            |detail| {
                let fields = detail
                    .fields
                    .into_iter()
                    .map(|mut row| {
                        let key = (self.selected.clone(), row.id.clone());
                        if let Some(invalid) = self.invalid.get(&key) {
                            row.text.clone_from(&invalid.text);
                        }
                        field_row(&row)
                    })
                    .collect::<Vec<_>>();
                (
                    detail.title,
                    detail.help,
                    detail.effective,
                    detail.origin,
                    detail.screen,
                    fields,
                )
            },
        );
        window.set_advanced_label(label.into());
        window.set_advanced_help(help.into());
        window.set_advanced_effective(effective.into());
        window.set_advanced_origin(origin.into());
        window.set_advanced_screen(screen.into());
        // Reuse the native inputs while their displayed values stay the same.
        if self.fields_key != self.selected || !same_fields(&fields, &self.fields) {
            self.fields_key.clone_from(&self.selected);
            window.set_advanced_fields(model(fields.clone()));
            self.fields = fields;
        }
    }

    fn select_error(
        &mut self,
        catalog: &[OptionDescriptor],
        request: &OptionRequest,
        error: Option<&FieldError>,
    ) {
        if self.engine_error.as_ref() == error {
            return;
        }
        self.engine_error = error.cloned();
        self.refused = None;
        let Some(error) = error else {
            return;
        };
        if request.values.contains_key(&error.field) && selected(catalog, &error.field).is_none() {
            self.pending_focus
                .get_or_insert_with(|| (error.field.clone(), "@reset".into()));
            return;
        }
        let descriptor = catalog
            .iter()
            .filter(|d| {
                error.field == d.key
                    || error
                        .field
                        .strip_prefix(&d.key)
                        .is_some_and(|suffix| suffix.starts_with('.'))
            })
            .max_by_key(|d| d.key.len());
        if let Some(descriptor) = descriptor {
            let suffix = error
                .field
                .strip_prefix(&descriptor.key)
                .unwrap_or_default();
            let target = (
                descriptor.key.clone(),
                format!("value{}", suffix.replace('.', "/")),
            );
            self.refused = Some(target.clone());
            self.pending_focus.get_or_insert(target);
        }
    }

    fn focus_field(&mut self) -> Option<String> {
        let (key, field) = self.pending_focus.as_ref()?;
        if *key != self.fields_key {
            return None;
        }
        if field == "@reset" {
            return self.pending_focus.take().map(|(_, field)| field);
        }
        if self.fields.is_empty() {
            return None;
        }
        let field = self
            .fields
            .iter()
            .find(|row| row.id == field.as_str() && row.kind != "readonly")
            .or_else(|| self.fields.iter().find(|row| row.kind != "readonly"))
            .map(|row| row.id.to_string());
        self.pending_focus = None;
        field
    }
}

impl SettingView {
    fn row(&self) -> CommonRow {
        let setting = &self.setting;
        CommonRow {
            section: setting.section.into(),
            option: setting.option.into(),
            field: field_row(&setting.field),
            unit: setting.unit.into(),
            hint: setting.hint.into(),
            nested: setting.nested,
            modified: setting.modified,
            error: self.error.as_str().into(),
        }
    }
}

fn field_row(row: &advanced::fields::FieldRow) -> FieldRow {
    let choice_index = row.choices.iter().position(|choice| *choice == row.text);
    FieldRow {
        id: row.id.as_str().into(),
        label: row.label.as_str().into(),
        kind: row.kind.as_str().into(),
        text: row.text.as_str().into(),
        choices: model(row.choices.iter().map(SharedString::from).collect()),
        choice_index: choice_index
            .and_then(|index| i32::try_from(index).ok())
            .unwrap_or(-1),
        help: row.help.as_str().into(),
    }
}

fn reindex_draft(field: String, action: &str) -> Option<String> {
    let Some((list, removed)) = action.rsplit_once("/@remove") else {
        return Some(field);
    };
    let Some(row) = field
        .strip_prefix(list)
        .and_then(|suffix| suffix.strip_prefix('/'))
    else {
        return Some(field);
    };
    let (index, suffix) = row
        .split_once('/')
        .map_or((row, ""), |(index, suffix)| (index, suffix));
    let (Ok(index), Ok(removed)) = (index.parse::<usize>(), removed.parse::<usize>()) else {
        return Some(field);
    };
    match index.cmp(&removed) {
        std::cmp::Ordering::Less => Some(field),
        std::cmp::Ordering::Equal => None,
        std::cmp::Ordering::Greater => {
            let index = index - 1;
            Some(if suffix.is_empty() {
                format!("{list}/{index}")
            } else {
                format!("{list}/{index}/{suffix}")
            })
        }
    }
}

fn selected<'a>(catalog: &'a [OptionDescriptor], key: &str) -> Option<&'a OptionDescriptor> {
    catalog.iter().find(|d| d.key == key)
}

fn same_fields(new: &[FieldRow], previous: &[FieldRow]) -> bool {
    new.len() == previous.len()
        && new.iter().zip(previous).all(|(a, b)| {
            a.id == b.id
                && a.label == b.label
                && a.kind == b.kind
                && a.text == b.text
                && a.choice_index == b.choice_index
                && a.help == b.help
                && a.choices.iter().eq(b.choices.iter())
        })
}
