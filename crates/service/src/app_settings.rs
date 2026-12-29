//! The desktop's own settings, kept in the `settings` table; a bad value reads as its default.

use mimamori_core::rules::{Preferences, SETTING_RANKING};
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::store::{self, Error, Store};

pub const SETTING_PLAYER_KIND: &str = "player.kind";
pub const SETTING_PLAYER_PATH: &str = "player.path";
pub const SETTING_PLAYER_ARGS: &str = "player.args";
pub const SETTING_SOURCES: &str = "sources.enabled";
pub const SETTING_NOTIFY: &str = "notify.enabled";
pub const SETTING_TRAY: &str = "app.tray";
pub const SETTING_SETUP_DONE: &str = "app.setup_done";
pub const SETTING_UPDATE_CHECK: &str = "app.update_check";
/// The resolutions the Settings screen offers.
pub const RESOLUTIONS: [&str; 3] = ["1080p", "720p", "480p"];
pub const DEFAULT_RESOLUTION: &str = "1080p";

/// Which player adapter plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerKind {
    Mpv,
    Mpc,
}

impl PlayerKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            PlayerKind::Mpv => "mpv",
            PlayerKind::Mpc => "mpc",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<PlayerKind> {
        match s {
            "mpv" => Some(PlayerKind::Mpv),
            "mpc" => Some(PlayerKind::Mpc),
            _ => None,
        }
    }
}

/// The chosen player.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayerSetting {
    pub kind: PlayerKind,
    /// Empty: find it on `PATH`.
    pub path: String,
    pub args: String,
}

impl PlayerSetting {
    /// The arguments split on whitespace.
    #[must_use]
    pub fn args_list(&self) -> Vec<String> {
        self.args.split_whitespace().map(str::to_owned).collect()
    }
}

/// A release source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SourceKind {
    Nyaa,
    SubsPlease,
}

impl SourceKind {
    const ALL: [SourceKind; 2] = [SourceKind::Nyaa, SourceKind::SubsPlease];

    fn as_str(self) -> &'static str {
        match self {
            SourceKind::Nyaa => "nyaa",
            SourceKind::SubsPlease => "subsplease",
        }
    }
}

/// Every desktop setting.
#[allow(clippy::struct_excessive_bools)] // the switches of Settings, one each
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppSettings {
    pub player: Option<PlayerSetting>,
    pub sources: Vec<SourceKind>,
    pub resolution: String,
    pub notify: bool,
    pub tray: bool,
    pub setup_done: bool,
    pub update_check: bool,
}

fn get(c: &Connection, key: &str) -> Option<Value> {
    store::get_setting(c, key).ok().flatten()
}

fn get_string(c: &Connection, key: &str) -> String {
    match get(c, key) {
        Some(Value::String(s)) => s,
        _ => String::new(),
    }
}

fn get_bool(c: &Connection, key: &str, default: bool) -> bool {
    get(c, key).and_then(|v| v.as_bool()).unwrap_or(default)
}

impl AppSettings {
    /// Read the settings; a missing or bad value is its default.
    #[must_use]
    pub fn read(c: &Connection) -> AppSettings {
        let player = get_string(c, SETTING_PLAYER_KIND);
        let player = PlayerKind::parse(&player).map(|kind| PlayerSetting {
            kind,
            path: get_string(c, SETTING_PLAYER_PATH),
            args: get_string(c, SETTING_PLAYER_ARGS),
        });
        let mut sources: Vec<SourceKind> = match get(c, SETTING_SOURCES) {
            Some(Value::Array(a)) => SourceKind::ALL
                .into_iter()
                .filter(|k| a.iter().any(|v| v.as_str() == Some(k.as_str())))
                .collect(),
            _ => Vec::new(),
        };
        if sources.is_empty() {
            sources = SourceKind::ALL.to_vec();
        }
        let resolution = get(c, SETTING_RANKING)
            .and_then(|v| {
                v.get("resolutions")?
                    .as_array()?
                    .first()?
                    .as_str()
                    .map(str::to_owned)
            })
            .filter(|r| RESOLUTIONS.contains(&r.as_str()))
            .unwrap_or_else(|| DEFAULT_RESOLUTION.to_owned());
        AppSettings {
            player,
            sources,
            resolution,
            notify: get_bool(c, SETTING_NOTIFY, true),
            tray: get_bool(c, SETTING_TRAY, true),
            setup_done: get_bool(c, SETTING_SETUP_DONE, false),
            update_check: get_bool(c, SETTING_UPDATE_CHECK, true),
        }
    }
}

/// Set the player; `None` deletes it.
///
/// # Errors
/// A store error.
pub fn set_player(c: &Connection, p: Option<&PlayerSetting>, now: i64) -> Result<(), Error> {
    let Some(p) = p else {
        for k in [
            SETTING_PLAYER_KIND,
            SETTING_PLAYER_PATH,
            SETTING_PLAYER_ARGS,
        ] {
            match store::delete_setting(c, k) {
                Ok(()) | Err(Error::NotFound) => {}
                Err(e) => return Err(e),
            }
        }
        return Ok(());
    };
    store::set_setting(c, SETTING_PLAYER_KIND, &json!(p.kind.as_str()), now)?;
    store::set_setting(c, SETTING_PLAYER_PATH, &json!(p.path), now)?;
    store::set_setting(c, SETTING_PLAYER_ARGS, &json!(p.args), now)
}

/// Set the enabled sources.
///
/// # Errors
/// `Error::Invalid` for an empty list; a store error otherwise.
pub fn set_sources(c: &Connection, s: &[SourceKind], now: i64) -> Result<(), Error> {
    if s.is_empty() {
        return Err(Error::Invalid(
            "at least one source must be enabled".to_owned(),
        ));
    }
    let names: Vec<&str> = SourceKind::ALL
        .into_iter()
        .filter(|k| s.contains(k))
        .map(SourceKind::as_str)
        .collect();
    store::set_setting(c, SETTING_SOURCES, &json!(names), now)
}

/// Make `res` the first resolution of the ranking (seeding the rules first).
///
/// # Errors
/// `Error::Invalid` when `res` is not in `RESOLUTIONS`; a store error otherwise.
pub fn set_resolution(st: &mut Store, res: &str, now: i64) -> Result<(), Error> {
    if !RESOLUTIONS.contains(&res) {
        return Err(Error::Invalid(format!("unknown resolution {res}")));
    }
    let prefs = Preferences::default();
    crate::rules::seed_from_config(st, &prefs, now)?;
    let mut ranking = crate::rules::read(st.conn(), &prefs)?.ranking;
    let mut list = vec![res.to_owned()];
    list.extend(ranking.resolutions.into_iter().filter(|r| r != res));
    ranking.resolutions = list;
    store::set_setting(
        st.conn(),
        SETTING_RANKING,
        &serde_json::to_value(&ranking)?,
        now,
    )
}

/// Set the notification switch.
///
/// # Errors
/// A store error.
pub fn set_notify(c: &Connection, on: bool, now: i64) -> Result<(), Error> {
    store::set_setting(c, SETTING_NOTIFY, &json!(on), now)
}

/// Set whether the app keeps running in the tray.
///
/// # Errors
/// A store error.
pub fn set_tray(c: &Connection, on: bool, now: i64) -> Result<(), Error> {
    store::set_setting(c, SETTING_TRAY, &json!(on), now)
}

/// Set whether the app looks for a newer version.
///
/// # Errors
/// A store error.
pub fn set_update_check(c: &Connection, on: bool, now: i64) -> Result<(), Error> {
    store::set_setting(c, SETTING_UPDATE_CHECK, &json!(on), now)
}

/// Record that first-run setup is done.
///
/// # Errors
/// A store error.
pub fn set_setup_done(c: &Connection, done: bool, now: i64) -> Result<(), Error> {
    store::set_setting(c, SETTING_SETUP_DONE, &json!(done), now)
}
