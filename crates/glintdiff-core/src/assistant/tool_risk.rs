//! How risky an agent's tool call is, going by the kinds the agent gives it.
//!
//! An agent classifies each tool call with an ACP [`ToolKind`] when it announces the call and
//! may give it another kind in any later update. A guard that went by the latest kind alone
//! would let a call announced as a read and re-labelled later, or the reverse, pass as the
//! harmless one. [`KindHistory`] keeps every kind a call has been given, and a call is judged
//! by the riskiest of them.

use agent_client_protocol::v1::schema::ToolKind;

/// How much a kind of tool call can do, from least to most.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ToolRisk {
    /// Reads, searches, thinking, a switch of mode: nothing outside the agent changes.
    Quiet,
    /// `other`, and any kind this build does not know: an MCP tool, a tool of the agent's own.
    Other,
    /// Fetching from the network.
    Fetch,
    /// Edits, deletions, moves and commands.
    Write,
}

impl ToolRisk {
    /// The risk of one kind. A call without a kind is not judged by it; see
    /// [`KindHistory::risk`].
    pub(crate) fn of(kind: ToolKind) -> Self {
        match kind {
            ToolKind::Read | ToolKind::Search | ToolKind::Think | ToolKind::SwitchMode => {
                Self::Quiet
            }
            ToolKind::Edit | ToolKind::Delete | ToolKind::Move | ToolKind::Execute => Self::Write,
            ToolKind::Fetch => Self::Fetch,
            _ => Self::Other,
        }
    }
}

/// Every kind one tool call has been given, in the order they first came.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct KindHistory {
    kinds: Vec<ToolKind>,
}

impl KindHistory {
    /// A history that starts with `kind`.
    pub(crate) fn of(kind: Option<ToolKind>) -> Self {
        let mut history = Self::default();
        history.note(kind);
        history
    }

    /// Adds the kind an announcement or update gives the call. An update without a kind
    /// changes nothing.
    pub(crate) fn note(&mut self, kind: Option<ToolKind>) {
        if let Some(kind) = kind
            && !self.kinds.contains(&kind)
        {
            self.kinds.push(kind);
        }
    }

    /// Adds every kind of `other`.
    pub(crate) fn extend(&mut self, other: &Self) {
        for kind in &other.kinds {
            self.note(Some(*kind));
        }
    }

    /// The riskiest kind the call has been given, or `None` while it has been given none.
    pub(crate) fn risk(&self) -> Option<ToolRisk> {
        self.kinds.iter().map(|kind| ToolRisk::of(*kind)).max()
    }

    /// The riskiest kind itself. Of kinds that are as risky, a command before a deletion, a
    /// deletion before a move and a move before an edit, so a call ever called a command is
    /// one; of any others the one that came first.
    pub(crate) fn riskiest(&self) -> Option<ToolKind> {
        let rank = |kind: ToolKind| {
            let within = match kind {
                ToolKind::Execute => 3,
                ToolKind::Delete => 2,
                ToolKind::Move => 1,
                _ => 0,
            };
            (ToolRisk::of(kind), within)
        };
        self.kinds.iter().copied().reduce(|worst, kind| {
            if rank(kind) > rank(worst) {
                kind
            } else {
                worst
            }
        })
    }

    /// Whether every kind the call has been given is a read, a search or a thought; true for
    /// a call given none.
    pub(crate) fn only_reads(&self) -> bool {
        self.kinds
            .iter()
            .all(|kind| matches!(kind, ToolKind::Read | ToolKind::Search | ToolKind::Think))
    }

    /// Whether the call has ever been called an edit, deletion, move or command.
    pub(crate) fn is_write(&self) -> bool {
        self.risk() == Some(ToolRisk::Write)
    }

    /// Whether the call has ever been given the kind `kind`.
    pub(crate) fn has(&self, kind: ToolKind) -> bool {
        self.kinds.contains(&kind)
    }

    /// Whether the call has ever been given a kind of the risk `risk`.
    pub(crate) fn any(&self, risk: ToolRisk) -> bool {
        self.kinds.iter().any(|kind| ToolRisk::of(*kind) == risk)
    }

    /// Whether every kind the call has been given is `kind`; true for a call given none.
    pub(crate) fn only(&self, kind: ToolKind) -> bool {
        self.kinds.iter().all(|seen| *seen == kind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_are_ranked_from_quiet_to_write() {
        for kind in [
            ToolKind::Read,
            ToolKind::Search,
            ToolKind::Think,
            ToolKind::SwitchMode,
        ] {
            assert_eq!(ToolRisk::of(kind), ToolRisk::Quiet, "{kind:?}");
        }
        assert_eq!(ToolRisk::of(ToolKind::Other), ToolRisk::Other);
        assert_eq!(ToolRisk::of(ToolKind::Fetch), ToolRisk::Fetch);
        for kind in [
            ToolKind::Edit,
            ToolKind::Delete,
            ToolKind::Move,
            ToolKind::Execute,
        ] {
            assert_eq!(ToolRisk::of(kind), ToolRisk::Write, "{kind:?}");
        }
        assert!(ToolRisk::Quiet < ToolRisk::Other);
        assert!(ToolRisk::Other < ToolRisk::Fetch);
        assert!(ToolRisk::Fetch < ToolRisk::Write);
    }

    #[test]
    fn a_call_is_judged_by_the_riskiest_kind_it_was_ever_given() {
        // Announced as a read, re-labelled a command: a command.
        let mut history = KindHistory::of(Some(ToolKind::Read));
        history.note(Some(ToolKind::Execute));
        assert!(history.is_write());
        // Announced as a command, re-labelled a read: still a command.
        let mut history = KindHistory::of(Some(ToolKind::Execute));
        history.note(Some(ToolKind::Read));
        history.note(None);
        assert!(history.is_write());
        assert_eq!(history.risk(), Some(ToolRisk::Write));

        let mut history = KindHistory::of(Some(ToolKind::Read));
        history.note(Some(ToolKind::Other));
        assert_eq!(history.risk(), Some(ToolRisk::Other));
        assert!(!history.is_write());

        assert_eq!(KindHistory::of(None).risk(), None);
        assert!(!KindHistory::default().is_write());
    }

    #[test]
    fn the_riskiest_kind_does_not_depend_on_the_order_the_kinds_came_in() {
        let order = [
            ToolKind::Read,
            ToolKind::Other,
            ToolKind::Fetch,
            ToolKind::Edit,
            ToolKind::Move,
            ToolKind::Delete,
            ToolKind::Execute,
        ];
        for (n, a) in order.iter().enumerate() {
            for b in &order[n..] {
                for (first, then) in [(a, b), (b, a)] {
                    let mut history = KindHistory::of(Some(*first));
                    history.note(Some(*then));
                    assert_eq!(history.riskiest(), Some(*b), "{first:?}, {then:?}");
                }
            }
        }
        assert_eq!(KindHistory::default().riskiest(), None);
    }

    #[test]
    fn only_reads_holds_for_reads_searches_and_thoughts() {
        assert!(KindHistory::default().only_reads());
        let mut history = KindHistory::of(Some(ToolKind::Read));
        history.note(Some(ToolKind::Search));
        history.note(Some(ToolKind::Think));
        assert!(history.only_reads());
        for kind in [
            ToolKind::SwitchMode,
            ToolKind::Other,
            ToolKind::Fetch,
            ToolKind::Edit,
            ToolKind::Execute,
        ] {
            let mut history = KindHistory::of(Some(ToolKind::Read));
            history.note(Some(kind));
            assert!(!history.only_reads(), "{kind:?}");
        }
    }

    #[test]
    fn every_kind_a_call_was_given_is_kept() {
        let mut history = KindHistory::of(Some(ToolKind::Other));
        history.note(Some(ToolKind::Execute));
        assert!(history.has(ToolKind::Other) && history.has(ToolKind::Execute));
        assert!(!history.has(ToolKind::Edit));
        assert!(history.any(ToolRisk::Other) && history.any(ToolRisk::Write));
        assert!(!history.any(ToolRisk::Fetch));
        assert!(!KindHistory::default().any(ToolRisk::Other));
    }

    #[test]
    fn only_holds_while_every_kind_is_the_one_asked_for() {
        assert!(KindHistory::default().only(ToolKind::Execute));
        let mut history = KindHistory::of(Some(ToolKind::Execute));
        history.note(None);
        assert!(history.only(ToolKind::Execute));
        // Two kinds of the same risk are still two kinds.
        history.note(Some(ToolKind::Edit));
        assert!(!history.only(ToolKind::Execute));
    }
}
