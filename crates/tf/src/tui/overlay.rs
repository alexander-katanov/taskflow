//! The overlay stack: every popup (input line, pickers, form, settings, help, …) is one `Overlay`
//! on `App::overlays`. Keys and the mouse go to the top overlay; with none open they go to the view.
//! Drawing goes bottom → top. Each kind is open at most once: pushing a kind that is already on the
//! stack replaces it (and puts it on top).

use super::*;

pub(super) enum Overlay {
    /// the `?` page: scroll offset
    Help(u16),
    /// the `U` page
    UpdateInfo,
    /// the one-line question / text box at the bottom
    Input(Input),
    /// the folder picker of the new-project flow and of a folder change
    Picker(Picker),
    /// the confirmation of a project's folder change
    Folder(Box<ops::FolderPlan>),
    /// the dispatcher filter list (f): the choices and the cursor
    DispPick((Vec<dispatch_events::LogFilter>, usize)),
    /// the search input at the bottom of the dispatcher pane (/); the query is `App::disp_search`
    DispSearch,
    /// the task form (E / n)
    Form(Box<Form>),
    /// project settings: the selected row (the tab and its state are in `App::settings_*`)
    Settings(usize),
    /// general settings (S): the selected row of its General tab
    General(usize),
    /// the tools screen (t in settings): on top of settings
    Tools(Box<ToolsView>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum OverlayKind {
    Help,
    UpdateInfo,
    Input,
    Picker,
    Folder,
    DispPick,
    DispSearch,
    Form,
    Settings,
    General,
    Tools,
}

impl Overlay {
    pub(super) fn kind(&self) -> OverlayKind {
        match self {
            Overlay::Help(_) => OverlayKind::Help,
            Overlay::UpdateInfo => OverlayKind::UpdateInfo,
            Overlay::Input(_) => OverlayKind::Input,
            Overlay::Picker(_) => OverlayKind::Picker,
            Overlay::Folder(_) => OverlayKind::Folder,
            Overlay::DispPick(_) => OverlayKind::DispPick,
            Overlay::DispSearch => OverlayKind::DispSearch,
            Overlay::Form(_) => OverlayKind::Form,
            Overlay::Settings(_) => OverlayKind::Settings,
            Overlay::General(_) => OverlayKind::General,
            Overlay::Tools(_) => OverlayKind::Tools,
        }
    }
}

impl App {
    /// The kind of the overlay on top, if any: the one that gets the keys and the mouse.
    pub(super) fn top_kind(&self) -> Option<OverlayKind> {
        self.overlays.last().map(Overlay::kind)
    }

    pub(super) fn has_overlay(&self, k: OverlayKind) -> bool {
        self.overlays.iter().any(|o| o.kind() == k)
    }

    /// Opens an overlay on top; one of the same kind that is already open is replaced.
    pub(super) fn push_overlay(&mut self, o: Overlay) {
        self.close_overlay(o.kind());
        self.overlays.push(o);
    }

    /// Closes the overlay of this kind (wherever it is on the stack).
    pub(super) fn close_overlay(&mut self, k: OverlayKind) {
        self.overlays.retain(|o| o.kind() != k);
    }

    pub(super) fn input(&self) -> Option<&Input> {
        self.overlays.iter().find_map(|o| if let Overlay::Input(i) = o { Some(i) } else { None })
    }

    pub(super) fn input_mut(&mut self) -> Option<&mut Input> {
        self.overlays.iter_mut().find_map(|o| if let Overlay::Input(i) = o { Some(i) } else { None })
    }

    pub(super) fn show_input(&mut self, i: Input) {
        self.push_overlay(Overlay::Input(i));
    }

    /// Closes the input and hands it over.
    pub(super) fn take_input(&mut self) -> Option<Input> {
        let at = self.overlays.iter().position(|o| o.kind() == OverlayKind::Input)?;
        match self.overlays.remove(at) {
            Overlay::Input(i) => Some(i),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn picker(&self) -> Option<&Picker> {
        self.overlays.iter().find_map(|o| if let Overlay::Picker(p) = o { Some(p) } else { None })
    }

    pub(super) fn picker_mut(&mut self) -> Option<&mut Picker> {
        self.overlays.iter_mut().find_map(|o| if let Overlay::Picker(p) = o { Some(p) } else { None })
    }

    pub(super) fn show_picker(&mut self, p: Picker) {
        self.push_overlay(Overlay::Picker(p));
    }

    pub(super) fn disp_pick(&self) -> Option<&(Vec<dispatch_events::LogFilter>, usize)> {
        self.overlays.iter().find_map(|o| if let Overlay::DispPick(d) = o { Some(d) } else { None })
    }

    pub(super) fn disp_pick_mut(&mut self) -> Option<&mut (Vec<dispatch_events::LogFilter>, usize)> {
        self.overlays.iter_mut().find_map(|o| if let Overlay::DispPick(d) = o { Some(d) } else { None })
    }

    pub(super) fn show_disp_pick(&mut self, d: (Vec<dispatch_events::LogFilter>, usize)) {
        self.push_overlay(Overlay::DispPick(d));
    }

    pub(super) fn form(&self) -> Option<&Form> {
        self.overlays.iter().find_map(|o| if let Overlay::Form(f) = o { Some(&**f) } else { None })
    }

    pub(super) fn form_mut(&mut self) -> Option<&mut Form> {
        self.overlays.iter_mut().find_map(|o| if let Overlay::Form(f) = o { Some(&mut **f) } else { None })
    }

    pub(super) fn show_form(&mut self, f: Form) {
        self.push_overlay(Overlay::Form(Box::new(f)));
    }

    pub(super) fn settings(&self) -> Option<usize> {
        self.overlays.iter().find_map(|o| if let Overlay::Settings(r) = o { Some(*r) } else { None })
    }

    /// Opens settings at this row, or moves the cursor of the open one (it keeps its place on the stack).
    pub(super) fn set_settings(&mut self, row: usize) {
        match self.overlays.iter_mut().find_map(|o| if let Overlay::Settings(r) = o { Some(r) } else { None }) {
            Some(r) => *r = row,
            None => self.overlays.push(Overlay::Settings(row)),
        }
    }

    pub(super) fn general(&self) -> Option<usize> {
        self.overlays.iter().find_map(|o| if let Overlay::General(r) = o { Some(*r) } else { None })
    }

    /// Like `set_settings`, for the general screen.
    pub(super) fn set_general(&mut self, row: usize) {
        match self.overlays.iter_mut().find_map(|o| if let Overlay::General(r) = o { Some(r) } else { None }) {
            Some(r) => *r = row,
            None => self.overlays.push(Overlay::General(row)),
        }
    }

    pub(super) fn tools(&self) -> Option<&ToolsView> {
        tools_in(&self.overlays)
    }

    pub(super) fn tools_mut(&mut self) -> Option<&mut ToolsView> {
        self.overlays.iter_mut().find_map(|o| if let Overlay::Tools(t) = o { Some(&mut **t) } else { None })
    }

    pub(super) fn show_tools(&mut self, t: ToolsView) {
        self.push_overlay(Overlay::Tools(Box::new(t)));
    }

    /// Closes the tools screen and hands it over.
    #[cfg(test)]
    pub(super) fn take_tools(&mut self) -> Option<ToolsView> {
        let at = self.overlays.iter().position(|o| o.kind() == OverlayKind::Tools)?;
        match self.overlays.remove(at) {
            Overlay::Tools(t) => Some(*t),
            _ => None,
        }
    }

    pub(super) fn help(&self) -> Option<u16> {
        self.overlays.iter().find_map(|o| if let Overlay::Help(t) = o { Some(*t) } else { None })
    }

    /// Sets the scroll of the open `?` page (nothing when it is closed).
    pub(super) fn set_help(&mut self, top: u16) {
        for o in &mut self.overlays {
            if let Overlay::Help(t) = o {
                *t = top;
            }
        }
    }
}

/// The tools screen among these overlays (a free function, so other fields of `App` stay borrowable).
pub(super) fn tools_in(overlays: &[Overlay]) -> Option<&ToolsView> {
    overlays.iter().find_map(|o| if let Overlay::Tools(t) = o { Some(&**t) } else { None })
}
