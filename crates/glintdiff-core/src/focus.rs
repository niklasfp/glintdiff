//! Which pane has the keyboard, shared by both frontends.
//!
//! The workspace has three panes: the file navigator, the main pane with the diff, and the
//! side panel. The first and the last can be hidden. `Tab` and `Shift-Tab` cycle the focus
//! through the panes that show, and a pane that is hidden while it has the focus hands it to
//! the main pane, which always shows.

/// The pane that has the keyboard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FocusPane {
    /// The file navigator.
    #[default]
    Files,
    /// The main pane: the diff, the Source view or a preview.
    Diff,
    /// The side panel (`inspector` in code and config keys).
    Inspector,
}

impl FocusPane {
    /// The pane `Tab` goes to: `Files` → `Diff` → side panel → `Files`, skipping a pane that
    /// is hidden.
    pub fn next(self, nav_open: bool, inspector_open: bool) -> Self {
        match self {
            Self::Files => Self::Diff,
            Self::Diff if inspector_open => Self::Inspector,
            Self::Diff | Self::Inspector if nav_open => Self::Files,
            Self::Diff | Self::Inspector => Self::Diff,
        }
    }

    /// The pane `Shift-Tab` goes to: [`Self::next`] the other way round.
    pub fn prev(self, nav_open: bool, inspector_open: bool) -> Self {
        match self {
            Self::Inspector => Self::Diff,
            Self::Diff if nav_open => Self::Files,
            Self::Diff | Self::Files if inspector_open => Self::Inspector,
            Self::Diff | Self::Files => Self::Diff,
        }
    }

    /// Whether the pane shows.
    pub fn is_shown(self, nav_open: bool, inspector_open: bool) -> bool {
        match self {
            Self::Files => nav_open,
            Self::Diff => true,
            Self::Inspector => inspector_open,
        }
    }

    /// The pane that has the keyboard once the panes show as given: this one while it shows,
    /// the main pane when it was hidden.
    pub fn or_shown(self, nav_open: bool, inspector_open: bool) -> Self {
        if self.is_shown(nav_open, inspector_open) {
            self
        } else {
            Self::Diff
        }
    }
}

#[cfg(test)]
mod tests {
    use super::FocusPane::{self, Diff, Files, Inspector};

    #[test]
    fn tab_cycles_through_the_panes_that_show() {
        assert_eq!(Files.next(true, true), Diff);
        assert_eq!(Diff.next(true, true), Inspector);
        assert_eq!(Inspector.next(true, true), Files);

        assert_eq!(Inspector.prev(true, true), Diff);
        assert_eq!(Diff.prev(true, true), Files);
        assert_eq!(Files.prev(true, true), Inspector);
    }

    #[test]
    fn a_hidden_pane_is_skipped() {
        // The side panel is hidden.
        assert_eq!(Diff.next(true, false), Files);
        assert_eq!(Files.prev(true, false), Diff);
        // The file navigator is hidden.
        assert_eq!(Inspector.next(false, true), Diff);
        assert_eq!(Diff.prev(false, true), Inspector);
        // Only the main pane shows.
        assert_eq!(Diff.next(false, false), Diff);
        assert_eq!(Diff.prev(false, false), Diff);
    }

    #[test]
    fn every_step_ends_on_a_pane_that_shows_or_the_main_pane() {
        for pane in [Files, Diff, Inspector] {
            for nav_open in [true, false] {
                for inspector_open in [true, false] {
                    for to in [
                        pane.next(nav_open, inspector_open),
                        pane.prev(nav_open, inspector_open),
                    ] {
                        assert!(
                            to.is_shown(nav_open, inspector_open),
                            "{pane:?} went to hidden {to:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_pane_that_is_hidden_hands_the_focus_to_the_main_pane() {
        assert_eq!(Files.or_shown(false, true), Diff);
        assert_eq!(Inspector.or_shown(true, false), Diff);
        assert_eq!(Files.or_shown(true, false), Files);
        assert_eq!(FocusPane::default(), Files);
    }
}
