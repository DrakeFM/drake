//! Narrow windows with two panes: which part folds in when the panes no
//! longer fit, and which comes back when there is room again.
//!
//! The sidebar folds first, as without split view (its own rule, run on
//! every width change). What is left is decided here, once the widths have
//! settled: the preview and the panes compete by what caused the shortage,
//! only the secondary pane ever folds, and a folded part comes back only at
//! a clearly larger width than the one it folded at.

/// What made the panes too narrow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cause {
    /// The window, or the row the panes sit in, got narrower.
    Window,
    /// The preview was widened (its divider or its notch keys).
    Preview,
}

/// The widths one decision is taken on, all in px.
#[derive(Clone, Copy, Debug)]
#[allow(clippy::struct_excessive_bools)] // the four facts of the layout a decision reads
pub(super) struct Widths {
    /// The secondary is shown.
    pub split: bool,
    /// The secondary is hidden for lack of space and may come back.
    pub secondary_folded: bool,
    /// The preview is shown (and not in theater).
    pub preview_shown: bool,
    /// The preview is hidden for lack of space and may come back.
    pub preview_folded: bool,
    /// The width the panes have, plus the sidebar's when it shows: the
    /// sidebar folds before anything here does.
    pub avail: i32,
    /// The width the preview takes with its divider while it shows, or
    /// would take when it comes back.
    pub preview: i32,
    /// The width two panes need: both minimums and the divider.
    pub need: i32,
    /// How much more than `need` a folded part waits for.
    pub slack: i32,
}

/// One step of folding or unfolding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Stay,
    FoldPreview,
    FoldSecondary,
    UnfoldSecondary,
    UnfoldPreview,
}

/// The next step for `w`, the shortage caused by `cause`. Narrowing folds
/// the preview before the secondary; widening the preview folds the
/// secondary. Folded parts come back in the reverse order, each at `slack`
/// px more than it needs.
pub(super) fn decide(w: Widths, cause: Cause) -> Step {
    if w.split {
        if w.avail >= w.need {
            return if w.preview_folded && !w.preview_shown {
                unfold_preview(w)
            } else {
                Step::Stay
            };
        }
        return if cause == Cause::Window && w.preview_shown {
            Step::FoldPreview
        } else {
            Step::FoldSecondary
        };
    }
    if w.secondary_folded {
        return if w.avail >= w.need.saturating_add(w.slack) {
            Step::UnfoldSecondary
        } else {
            Step::Stay
        };
    }
    if w.preview_folded && !w.preview_shown {
        // The secondary was hidden by hand: the preview no longer competes.
        return Step::UnfoldPreview;
    }
    Step::Stay
}

fn unfold_preview(w: Widths) -> Step {
    let left = w.avail.saturating_sub(w.preview);
    if left >= w.need.saturating_add(w.slack) {
        Step::UnfoldPreview
    } else {
        Step::Stay
    }
}

#[cfg(test)]
mod tests {
    use super::{decide, Cause, Step, Widths};

    fn split(avail: i32) -> Widths {
        Widths {
            split: true,
            secondary_folded: false,
            preview_shown: false,
            preview_folded: false,
            avail,
            preview: 300,
            need: 505,
            slack: 60,
        }
    }

    #[test]
    fn two_panes_that_fit_stay() {
        assert_eq!(decide(split(505), Cause::Window), Step::Stay);
        assert_eq!(decide(split(900), Cause::Preview), Step::Stay);
    }

    #[test]
    fn a_narrower_window_folds_the_preview_before_a_pane() {
        let w = Widths {
            preview_shown: true,
            ..split(504)
        };
        assert_eq!(decide(w, Cause::Window), Step::FoldPreview);
        assert_eq!(decide(split(504), Cause::Window), Step::FoldSecondary);
    }

    #[test]
    fn a_wider_preview_wins_and_the_secondary_folds() {
        let w = Widths {
            preview_shown: true,
            ..split(400)
        };
        assert_eq!(decide(w, Cause::Preview), Step::FoldSecondary);
    }

    #[test]
    fn a_folded_secondary_comes_back_only_at_a_clearly_larger_width() {
        let folded = |avail| Widths {
            split: false,
            secondary_folded: true,
            ..split(avail)
        };
        assert_eq!(decide(folded(504), Cause::Window), Step::Stay);
        assert_eq!(decide(folded(560), Cause::Window), Step::Stay);
        assert_eq!(decide(folded(565), Cause::Window), Step::UnfoldSecondary);
    }

    #[test]
    fn a_hidden_secondary_the_user_closed_never_comes_back() {
        let w = Widths {
            split: false,
            ..split(5000)
        };
        assert_eq!(decide(w, Cause::Window), Step::Stay);
    }

    #[test]
    fn a_folded_preview_comes_back_after_the_secondary_with_room_for_both() {
        let both_folded = |avail| Widths {
            split: false,
            secondary_folded: true,
            preview_folded: true,
            ..split(avail)
        };
        assert_eq!(
            decide(both_folded(600), Cause::Window),
            Step::UnfoldSecondary
        );
        let preview_folded = |avail| Widths {
            preview_folded: true,
            ..split(avail)
        };
        assert_eq!(decide(preview_folded(800), Cause::Window), Step::Stay);
        assert_eq!(
            decide(preview_folded(865), Cause::Window),
            Step::UnfoldPreview
        );
    }

    #[test]
    fn a_folded_preview_returns_once_the_user_hid_the_secondary() {
        let w = Widths {
            split: false,
            preview_folded: true,
            ..split(100)
        };
        assert_eq!(decide(w, Cause::Window), Step::UnfoldPreview);
    }

    #[test]
    fn a_width_around_the_limit_does_not_flip() {
        let mut w = split(504);
        let mut flips = 0;
        for avail in [504, 506, 503, 520, 540, 510, 500, 530, 564, 540] {
            w.avail = avail;
            match decide(w, Cause::Window) {
                Step::FoldSecondary => {
                    w.split = false;
                    w.secondary_folded = true;
                    flips += 1;
                }
                Step::UnfoldSecondary => {
                    w.split = true;
                    w.secondary_folded = false;
                    flips += 1;
                }
                _ => {}
            }
        }
        assert_eq!(flips, 1, "one fold, no return below need + slack");
    }
}
