//! The per-episode ledger types the gates read, ported from mimamori's `internal/ledger`
//! (`ledger.go`: states, actors, `IsRequest`, `Excludes`) and `store.EpisodeRecord`. One state
//! per (series, episode): that is what makes "downloaded once, then deleted" stick. Nothing
//! here is store-backed.

/// An episode's state. An episode without a ledger row has no history and behaves like
/// [`EpisodeState::Wanted`]; it is `None` in [`EpisodeRecord::state`], as is an unknown state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EpisodeState {
    /// To be downloaded when it is expected (aired) and no gate says otherwise. Set by the
    /// user (re-request) or when a download failed or stalled.
    Wanted,
    /// A download that holds it is queued, downloading or stalled.
    Downloading,
    /// A present library file holds it.
    OnDisk,
    /// On disk, and a better release is downloading to replace the file. Behaves like
    /// `OnDisk` everywhere else.
    Upgrading,
    /// It was on disk or downloaded, and is gone. Not wanted again.
    AcquiredRemoved,
    /// Gone after the user watched it (list progress), or marked so. Not wanted.
    Watched,
    /// The user does not want it. Not wanted.
    Skipped,
    /// A rule or the user keeps it from being downloaded. Not wanted.
    Blocked,
    /// No source can supply it (set by the user for now). Not wanted.
    Unavailable,
}

impl EpisodeState {
    /// The state's name as mimamori stores it (`acquired_removed`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wanted => "wanted",
            Self::Downloading => "downloading",
            Self::OnDisk => "on_disk",
            Self::Upgrading => "upgrading",
            Self::AcquiredRemoved => "acquired_removed",
            Self::Watched => "watched",
            Self::Skipped => "skipped",
            Self::Blocked => "blocked",
            Self::Unavailable => "unavailable",
        }
    }

    /// Every state, in mimamori's order.
    pub const ALL: [EpisodeState; 9] = [
        Self::Wanted,
        Self::Downloading,
        Self::OnDisk,
        Self::Upgrading,
        Self::AcquiredRemoved,
        Self::Watched,
        Self::Skipped,
        Self::Blocked,
        Self::Unavailable,
    ];

    /// The state named `s` (exact match); the inverse of [`EpisodeState::as_str`].
    #[must_use]
    pub fn parse(s: &str) -> Option<EpisodeState> {
        Self::ALL.into_iter().find(|st| st.as_str() == s)
    }
}

/// Whether `actor` may move an episode from `from` (`None`: no row) to `to`.
#[must_use]
pub fn allowed(from: Option<EpisodeState>, to: EpisodeState, actor: &str) -> bool {
    use EpisodeState::{
        AcquiredRemoved, Blocked, Downloading, OnDisk, Skipped, Unavailable, Upgrading, Wanted,
        Watched,
    };
    if from == Some(to) {
        return false;
    }
    match actor {
        ACTOR_LIBRARY => match to {
            OnDisk => matches!(
                from,
                None | Some(Wanted | Downloading | AcquiredRemoved | Unavailable | Upgrading)
            ),
            AcquiredRemoved | Wanted => matches!(from, Some(OnDisk | Upgrading)),
            _ => false,
        },
        ACTOR_DISPATCH => match to {
            Upgrading => from == Some(OnDisk),
            OnDisk => from == Some(Upgrading),
            Downloading => matches!(from, None | Some(Wanted | Unavailable)),
            Wanted => from == Some(Downloading),
            AcquiredRemoved => matches!(from, Some(Downloading) | None),
            _ => false,
        },
        ACTOR_LIST => to == Watched && from == Some(AcquiredRemoved),
        ACTOR_UNDO => to == Wanted && from == Some(Skipped),
        _ => matches!(to, Wanted | Watched | Skipped | Blocked | Unavailable),
    }
}

/// One episode's ledger row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpisodeRecord {
    pub series_id: i64,
    pub episode: u32,
    /// `None`: no state or an unknown one; it excludes nothing.
    pub state: Option<EpisodeState>,
    pub download_id: Option<i64>,
    pub local_file_id: Option<i64>,
    pub local_path: String,
    /// Who made the last transition (the `ACTOR_*` constants).
    pub actor: String,
    pub reason: String,
    /// Unix seconds.
    pub updated_at: i64,
}

/// Actor: the library scan; a file appeared or disappeared.
pub const ACTOR_LIBRARY: &str = "library";
/// Actor: the dispatcher; a download was added, finished, failed, stalled.
pub const ACTOR_DISPATCH: &str = "dispatch";
/// Actor: the list provider's progress (`AniList` sync).
pub const ACTOR_LIST: &str = "list";
/// Actor: a person, through the API, UI or CLI.
pub const ACTOR_USER: &str = "user";
/// Actor: a person undid a skip or a reject ("download again" of a skipped episode). The
/// episode is plain missing again, not a request: the gates apply to it.
pub const ACTOR_UNDO: &str = "undo";

/// Whether `rec` is an explicit request: wanted, set by a person ("download again" of a
/// missing, removed, blocked, watched or unavailable episode) or another non-automatic actor.
/// An undone skip ([`ACTOR_UNDO`]) and the states the dispatcher and the library scan set are
/// plain missing.
#[must_use]
pub fn is_request(rec: &EpisodeRecord) -> bool {
    rec.state == Some(EpisodeState::Wanted)
        && rec.actor != ACTOR_DISPATCH
        && rec.actor != ACTOR_LIBRARY
        && rec.actor != ACTOR_UNDO
}

/// Whether an episode in state `s` is kept out of the wanted episodes. `Wanted`,
/// `Downloading`, `OnDisk` (and `Upgrading`) mirror facts the wanted calculator reads itself
/// (in-flight downloads, the inventory), so they do not exclude anything here.
#[must_use]
pub fn excludes(s: Option<EpisodeState>) -> bool {
    matches!(
        s,
        Some(
            EpisodeState::AcquiredRemoved
                | EpisodeState::Watched
                | EpisodeState::Skipped
                | EpisodeState::Blocked
                | EpisodeState::Unavailable
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(state: Option<EpisodeState>, actor: &str) -> EpisodeRecord {
        EpisodeRecord {
            series_id: 1,
            episode: 1,
            state,
            download_id: None,
            local_file_id: None,
            local_path: String::new(),
            actor: actor.to_owned(),
            reason: String::new(),
            updated_at: 0,
        }
    }

    #[test]
    fn excludes_only_the_settled_states() {
        assert!(!excludes(None));
        for s in [
            EpisodeState::Wanted,
            EpisodeState::Downloading,
            EpisodeState::OnDisk,
            EpisodeState::Upgrading,
        ] {
            assert!(!excludes(Some(s)), "{}", s.as_str());
        }
        for s in [
            EpisodeState::AcquiredRemoved,
            EpisodeState::Watched,
            EpisodeState::Skipped,
            EpisodeState::Blocked,
            EpisodeState::Unavailable,
        ] {
            assert!(excludes(Some(s)), "{}", s.as_str());
        }
    }

    #[test]
    fn requests_are_wanted_by_a_person() {
        let w = Some(EpisodeState::Wanted);
        assert!(is_request(&rec(w, ACTOR_USER)));
        assert!(is_request(&rec(w, ACTOR_LIST)));
        assert!(!is_request(&rec(w, ACTOR_DISPATCH)));
        assert!(!is_request(&rec(w, ACTOR_LIBRARY)));
        assert!(!is_request(&rec(w, ACTOR_UNDO)));
        assert!(!is_request(&rec(Some(EpisodeState::Skipped), ACTOR_USER)));
        assert!(!is_request(&rec(None, ACTOR_USER)));
    }

    #[test]
    fn allowed_by_actor() {
        use EpisodeState::{OnDisk, Skipped, Wanted};
        assert!(allowed(None, OnDisk, ACTOR_LIBRARY));
        assert!(!allowed(Some(OnDisk), OnDisk, ACTOR_USER));
        assert!(allowed(Some(Skipped), Wanted, ACTOR_UNDO));
        assert!(!allowed(Some(OnDisk), Wanted, ACTOR_UNDO));
        assert!(allowed(None, Skipped, ACTOR_USER));
        assert!(!allowed(None, OnDisk, ACTOR_USER));
    }

    #[test]
    fn parse_inverts_as_str() {
        for s in EpisodeState::ALL {
            assert_eq!(EpisodeState::parse(s.as_str()), Some(s));
        }
        assert_eq!(EpisodeState::parse(""), None);
    }

    #[test]
    fn state_names() {
        assert_eq!(EpisodeState::AcquiredRemoved.as_str(), "acquired_removed");
        assert_eq!(EpisodeState::OnDisk.as_str(), "on_disk");
    }
}
