//! What the identification engine knows about one catalog entry (mimamori `catalog.go`).

/// Where a searchable name came from. User names beat main titles, which beat synonyms and
/// then folder names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TitleKind {
    /// The title the metadata provider gives.
    Main,
    /// A synonym the metadata provider lists.
    Synonym,
    /// An alias the user added.
    User,
    /// A name learned from a library folder.
    Folder,
}

/// One searchable name of a series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Title {
    /// The name as written.
    pub text: String,
    /// Where it came from.
    pub kind: TitleKind,
}

/// What the identification engine knows about one catalog entry.
#[derive(Debug, Clone, Default)]
pub struct Series {
    /// The internal series ID. Entries that are not in the catalog have negative IDs
    /// ([`untracked`](super::untracked) for `AniList` entries).
    pub id: i64,
    /// The `AniList` ID. `None` means `id` is taken to be the `AniList` ID (hand-built
    /// catalogs in tests).
    pub anilist_id: Option<u32>,
    /// `AniList`'s `MediaFormat`: TV, `TV_SHORT`, MOVIE, SPECIAL, OVA, ONA, MUSIC.
    pub format: String,
    /// `AniList`'s `MediaStatus`: FINISHED, RELEASING, `NOT_YET_RELEASED`, ...
    pub status: String,
    /// The episode count, 0 when unknown.
    pub episodes: u32,
    /// The next episode to air, 0 when nothing is scheduled.
    pub next_airing_ep: u32,
    /// The season year, 0 when unknown.
    pub year: u32,
    /// Every searchable name with its kind.
    pub titles: Vec<Title>,
    /// The related entries (SEQUEL relations) by series ID. Entries that are not in the
    /// catalog have negative IDs.
    pub sequels: Vec<i64>,
    /// The related entries (PREQUEL relations) by series ID.
    pub prequels: Vec<i64>,
    /// The related entries (PARENT relations) by series ID.
    pub parents: Vec<i64>,
}

impl Series {
    /// Reports whether the format is a regular series that seasons count in.
    pub(super) fn is_episodic(&self) -> bool {
        matches!(self.format.as_str(), "TV" | "TV_SHORT" | "ONA" | "")
    }

    /// The highest episode number that can exist right now: the count for a finished show,
    /// the next airing episode for an airing one (it may be out a little early), and 0 (no
    /// limit) when neither is known.
    pub(super) fn max_episode(&self) -> u32 {
        match self.status.as_str() {
            "RELEASING" if self.next_airing_ep > 0 => self.next_airing_ep,
            "NOT_YET_RELEASED" => self.next_airing_ep,
            _ => self.episodes,
        }
    }
}
