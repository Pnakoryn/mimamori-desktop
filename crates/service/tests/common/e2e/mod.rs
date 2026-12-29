//! The e2e harness (#109), ported from mimamori v0.1.0 `internal/e2e` (`harness.go` `run`,
//! `runStep`, `check`; `fakes.go`): a scenario of `testdata/shared/scenarios/` runs against a
//! fresh world (a file store, a library tree, `FakeList` for `AniList`, the real nyaa service
//! against a fake HTTP server, the fake engine in qBittorrent's place, a fake clock) through the
//! desktop's orchestrator, and every step's expectations are checked as Go checks them.
//!
//! The desktop's allowed differences from Go are mapped in one place each, with a comment:
//! the hash, tags and foreign torrents in `world.rs`; dry-run and `kind: plan` steps here
//! (`step_options`). A key this harness does not handle yet fails the scenario with
//! `unsupported: <key>` (`unsupported`), never a silent pass.
#![allow(dead_code)]

pub mod scenario;

mod checks;
mod http;
mod ledger;
mod queue;
mod world;

use std::cell::RefCell;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mimamori_core::gates;
use mimamori_core::rules::{Preferences, Ranking, SETTING_RANKING};
use mimamori_service::diskguard::Free;
use mimamori_service::dispatch::{SETTING_APPROVAL_EXPIRY, SETTING_MODE, SETTING_STALL_TIMEOUT};
use mimamori_service::follow;
use mimamori_service::listsync::{List, Mapping, Syncer};
use mimamori_service::manual::ManualService;
use mimamori_service::orchestrator::{self, Deps, Kind, Orchestrator, RunResult, ScheduleSource};
use mimamori_service::planner;
use mimamori_service::source::{self, Cancel, ConnStore, nyaa, subsplease};
use mimamori_service::store::{self, Store};
use mimamori_service::wanted::parse_go_duration;

pub use scenario::{Scenario, load};

use scenario::{Config, Step, Variant};
use world::{Clock, Item, Nyaa, Qbit, Subsplease, SwitchList};

/// The list statuses that keep a series monitored when the scenario names none (the three
/// Go's `archive_test.go` syncs with; scenario 31 names them).
const STATUSES: [&str; 3] = ["CURRENT", "REPEATING", "PLANNING"];

/// Runs every variant (or the scenario once) and every step of `s` against a fresh world.
///
/// # Errors
/// One line per failed check, `<scenario>[/<variant>] step <n> (<name>): <what>`; or
/// `<scenario>: unsupported: <key>` for each key the harness does not handle yet.
pub fn run_scenario(s: &Scenario) -> Result<(), String> {
    if !s.skip.is_empty() {
        eprintln!("skipped {}: {}", s.name, s.skip);
        return Ok(());
    }
    let keys = unsupported(s);
    if !keys.is_empty() {
        return Err(keys
            .iter()
            .map(|k| format!("{}: unsupported: {k}", s.name))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let errs = if s.variants.is_empty() {
        run_once(s, None)
    } else {
        s.variants
            .iter()
            .flat_map(|v| {
                // Each variant is a fresh world; its failures are named `<scenario>/<variant>`.
                let named = Scenario {
                    name: format!("{}/{}", s.name, v.name),
                    ..s.clone()
                };
                run_once(&named, Some(v))
            })
            .collect()
    };
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("\n"))
    }
}

/// `load(name)` then `run_scenario`.
///
/// # Errors
/// As `load` and `run_scenario`.
pub fn run(name: &str) -> Result<(), String> {
    run_scenario(&load(name)?)
}

/// The keys of `s` this harness does not handle yet (the later packets add them).
fn unsupported(s: &Scenario) -> Vec<String> {
    let mut out = Vec::new();
    let mut need = |on: bool, key: &str| {
        if on && !out.iter().any(|k| k == key) {
            out.push(key.to_owned());
        }
    };
    let c = &s.config;
    need(!s.mal.is_empty() || s.mal_api, "mal");
    need(!s.offline.is_empty(), "offline");
    need(!s.kitsu.is_empty(), "kitsu");
    need(!s.tosho.is_empty() || c.animetosho, "animetosho");
    need(!s.torznab.is_empty() || c.torznab, "torznab");
    need(c.mode == "dry_run", "config.mode: dry_run");
    for st in &s.steps {
        need(
            !matches!(
                st.kind.as_str(),
                "" | "run" | "plan" | "manual" | "sync" | "feeds" | "backfill" | "track" | "scan"
            ),
            &format!("kind: {}", st.kind),
        );
        need(
            st.kind == "manual" && st.dry_run,
            "kind: manual with dry_run",
        );
        need(st.set_mal.is_some() || st.mal_down, "set_mal");
        need(st.set_kitsu.is_some() || st.kitsu_down, "set_kitsu");
        need(!st.resolve_conflicts.is_empty(), "resolve_conflicts");
        need(!st.add_torznab.is_empty() || st.torznab_down, "torznab");
        need(st.tosho_down, "tosho_down");
        need(st.nyaa_blocked, "nyaa_blocked");
        let e = &st.expect;
        need(e.series_count.is_some(), "expect.series_count");
        need(e.external_ids.is_some(), "expect.external_ids");
        need(e.conflicts.is_some(), "expect.conflicts");
        need(e.lookups.is_some(), "expect.lookups");
        need(e.tosho_queries.is_some(), "expect.tosho_queries");
        need(
            e.torznab_queries.is_some() || e.torznab_key_not_stored,
            "expect.torznab",
        );
    }
    out
}

/// A fresh folder under the temp dir, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<TempDir, String> {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let p = std::env::temp_dir().join(format!("mimamori-e2e-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        Ok(TempDir(p))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A Go duration as whole seconds.
fn duration(text: &str) -> Result<i64, String> {
    parse_go_duration(text)
        .map(|ns| ns / 1_000_000_000)
        .ok_or_else(|| format!("duration {text:?} does not parse"))
}

/// The preferences of the config (Go `buildConfig`).
fn preferences(c: &Config) -> Preferences {
    let mut p = Preferences {
        groups: c.groups.clone(),
        ..Preferences::default()
    };
    if !c.resolution.is_empty() {
        p.resolution.clone_from(&c.resolution);
    }
    p
}

/// The base gates: the defaults with the config's merge patch (Go `applyGates`).
fn base_gates(c: &Config, v: Option<&Variant>) -> Result<gates::Config, String> {
    let patch = ledger::variant_patch(c.gates.as_ref(), v)?;
    gates::Config::default()
        .apply(patch.as_ref())
        .map_err(|r| format!("gates {:?}: {}", c.gates, r.error))
}

/// The settings Go reads from its config, as the desktop's settings; the language and format
/// preferences as the settings page stores them (Go `storeMedia`).
fn store_settings(
    st: &mut Store,
    s: &Scenario,
    prefs: &Preferences,
    now: i64,
) -> Result<(), String> {
    let c = &s.config;
    let set = |st: &Store, key: &str, json: &str| {
        store::set_setting_raw(st.conn(), key, json, now).map_err(|e| format!("{key}: {e}"))
    };
    let mode = if c.mode == "approve" { "ask" } else { "auto" };
    set(st, SETTING_MODE, &format!("\"{mode}\""))?;
    if !c.stall_timeout.is_empty() {
        set(
            st,
            SETTING_STALL_TIMEOUT,
            &duration(&c.stall_timeout)?.to_string(),
        )?;
    }
    if !c.approval_expire.is_empty() {
        set(
            st,
            SETTING_APPROVAL_EXPIRY,
            &duration(&c.approval_expire)?.to_string(),
        )?;
    }
    if let Some(media) = &c.media {
        mimamori_service::rules::seed(st, prefs, now).map_err(|e| format!("rules: {e}"))?;
        let v = store::get_setting(st.conn(), SETTING_RANKING)
            .map_err(|e| format!("ranking: {e}"))?
            .unwrap_or_default();
        let mut rk: Ranking = serde_json::from_value(v).map_err(|e| format!("ranking: {e}"))?;
        rk.media = Some(media.clone());
        rk.validate().map_err(|e| format!("ranking: {e}"))?;
        let v = serde_json::to_value(&rk).map_err(|e| format!("ranking: {e}"))?;
        store::set_setting(st.conn(), SETTING_RANKING, &v, now)
            .map_err(|e| format!("ranking: {e}"))?;
    }
    Ok(())
}

/// The options of a step (Go `runStep`).
fn step_options(step: &Step) -> Result<orchestrator::Options, String> {
    let kind = match step.kind.as_str() {
        "" | "run" | "plan" => Kind::Run,
        k => Kind::parse(k).ok_or_else(|| format!("unknown step kind {k:?}"))?,
    };
    let mut opts = orchestrator::options_for(kind);
    // Allowed difference: the desktop has no dry run and no plan kind. Such a step is a
    // plan-only pass (no engine call, no track, dispatch skipped); `kind: plan` is Go's
    // `OptionsFor(KindPlan)`: a run without track that saves no planner state.
    if step.kind == "plan" {
        opts.track = false;
        opts.save_state = false;
        opts.plan_only = true;
    }
    if step.dry_run {
        opts.plan_only = true;
    }
    opts.sync &= !step.no_sync;
    opts.scan &= !step.no_scan;
    opts.ignore_backoff = step.ignore_backoff;
    Ok(opts)
}

/// The result `check` gets for a `kind: manual` step, which runs no pipeline (Go passes an
/// empty `orchestrator.Result`).
fn empty_result() -> RunResult {
    RunResult {
        run_id: 0,
        kind: Kind::Run,
        queue: false,
        started: 0,
        finished: 0,
        stats: orchestrator::Stats::default(),
        error: None,
        sync: None,
        plan: None,
        dispatch: None,
        track: None,
        events: Vec::new(),
    }
}

/// Runs the scenario once; the failures.
fn run_once(s: &Scenario, v: Option<&Variant>) -> Vec<String> {
    match World::run(s, v) {
        Ok(errs) => errs,
        Err(e) => vec![format!("{}: {e}", s.name)],
    }
}

/// What a step changes and checks against, besides the store.
pub struct World<'w> {
    pub qbit: &'w Qbit,
    pub nyaa: &'w Mutex<Nyaa>,
    pub subsplease: &'w Mutex<Subsplease>,
    pub list: &'w SwitchList,
    pub catalog: &'w std::collections::BTreeMap<i64, serde_json::Map<String, serde_json::Value>>,
    pub clock: &'w Clock,
    pub library: PathBuf,
    /// The manual search and grab, on the planner's nyaa service.
    pub manual: &'w ManualService<'w>,
    /// Where `unmount_library` puts the library's entries.
    pub stash: PathBuf,
}

impl World<'_> {
    /// Every source's releases in Go's order (`findFeedLocked`: nyaa, then `SubsPlease`).
    pub fn feeds(&self) -> Vec<Item> {
        let mut out = self
            .nyaa
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .feeds
            .clone();
        out.extend(
            self.subsplease
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .feeds
                .iter()
                .cloned(),
        );
        out
    }

    /// Go `run`: builds the world, then runs the steps until one fails.
    #[allow(clippy::too_many_lines)] // Go's `run`: one block per fake
    fn run(s: &Scenario, variant: Option<&Variant>) -> Result<Vec<String>, String> {
        let tmp = TempDir::new()?;
        let library = tmp.0.join("library");
        std::fs::create_dir_all(&library).map_err(|e| format!("library: {e}"))?;
        if !s.library_from.is_empty() {
            world::copy_layout(&library, &s.library_from)?;
        }
        world::write_library(&library, &s.library)?;
        let db = tmp.0.join("mimamori.db");
        let mut st = Store::open(&db).map_err(|e| format!("store: {e}"))?;
        let clock = Clock::new(crate::common::rfc3339(
            s.now.as_deref().unwrap_or(scenario::DEFAULT_NOW),
        ));
        let now = clock.get();
        // No library function adds a root yet: the row as `common/library.rs` writes it.
        st.conn()
            .execute(
                "INSERT INTO library_roots (id, path, added_at) VALUES (1, ?1, ?2)",
                (library.display().to_string(), now),
            )
            .map_err(|e| format!("library root: {e}"))?;
        let prefs = preferences(&s.config);
        let gates = base_gates(&s.config, variant)?;
        store_settings(&mut st, s, &prefs, now)?;
        if let Some(v) = variant {
            ledger::store_variant(&st, v, now)?;
        }

        let catalog = world::catalog()?;
        let list = SwitchList(RefCell::new(world::fake_list(&catalog, &s.anilist, false)?));
        let statuses = if s.config.statuses.is_empty() {
            STATUSES.iter().map(|&x| x.to_owned()).collect()
        } else {
            s.config.statuses.clone()
        };
        let syncer = Syncer::new(
            Some(List {
                service: &list,
                statuses,
            }),
            None,
            Mapping::default(),
        );
        let follow = follow::Service {
            lists: Some(&syncer),
            base: gates.clone(),
        };

        let nyaa_state = Arc::new(Mutex::new(Nyaa {
            feeds: world::expand(&s.feeds),
            ..Nyaa::default()
        }));
        let shared = Arc::clone(&nyaa_state);
        let server = http::Server::serve(Arc::new(move |t: &str| world::serve_nyaa(&shared, t)));
        nyaa_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .url = server.url();
        // The sandbox sets HTTP_PROXY; the loopback server is reached directly.
        let http = source::http_client()
            .no_proxy()
            .build()
            .map_err(|e| format!("HTTP client: {e}"))?;
        // The app opens a second connection on the same file for the sources.
        let src_store = Store::open(&db).map_err(|e| format!("store: {e}"))?;
        let client = nyaa::Client::new(nyaa::Options {
            base_url: server.url(),
            min_interval: Duration::from_millis(1),
            cache_ttl: None,
            max_retries: Some(0),
            backoff: Duration::ZERO,
            user_agent: String::new(),
            http: Some(http),
            store: Some(Arc::new(ConnStore::new(src_store))),
            now: clock.now_fn(),
            sleep: Clock::sleep_fn(),
            cancel: Cancel::new(),
        })
        .map_err(|e| format!("nyaa: {e}"))?;
        let nyaa_svc = nyaa::Service::new(client).map_err(|e| format!("nyaa: {e}"))?;

        // `SubsPlease` (Go: an airing source when `config.subsplease`), on its own server; the
        // desktop also reads its schedule from it.
        let sp_state = Arc::new(Mutex::new(Subsplease {
            feeds: world::expand(&s.subsplease),
            ..Subsplease::default()
        }));
        let shared = Arc::clone(&sp_state);
        let sp_server =
            http::Server::serve(Arc::new(move |t: &str| world::serve_subsplease(&shared, t)));
        let sp_svc = if s.config.subsplease {
            let http = source::http_client()
                .no_proxy()
                .build()
                .map_err(|e| format!("HTTP client: {e}"))?;
            let src_store = Store::open(&db).map_err(|e| format!("store: {e}"))?;
            let client = subsplease::Client::new(subsplease::Options {
                base_url: sp_server.url(),
                resolution: String::new(),
                min_interval: Duration::from_millis(1),
                cache_ttl: None,
                max_retries: Some(0),
                backoff: Duration::ZERO,
                user_agent: String::new(),
                http: Some(http),
                store: Some(Arc::new(ConnStore::new(src_store))),
                now: clock.now_fn(),
                sleep: Clock::sleep_fn(),
                cancel: Cancel::new(),
            })
            .map_err(|e| format!("subsplease: {e}"))?;
            Some(subsplease::Service::new(client).map_err(|e| format!("subsplease: {e}"))?)
        } else {
            None
        };

        let qbit = Qbit::new();
        {
            let n = nyaa_state.lock().unwrap_or_else(PoisonError::into_inner);
            for tr in &s.qbit {
                qbit.upsert(tr, &n.feeds)?;
            }
        }
        let planner_opts = planner::Options {
            now: clock.now_fn(),
            ..planner::Options::default()
        };
        let manual = ManualService {
            source: Some(&nyaa_svc),
            relations: None,
            preferences: prefs.clone(),
            options: planner_opts.clone(),
        };
        let free: Free = Arc::new(|_: &std::path::Path| Ok(1 << 50));
        let mut orc = Orchestrator::new(Deps {
            engine: &qbit.engine,
            source: Some(&nyaa_svc),
            airing: sp_svc.iter().map(|s| s as &dyn source::Source).collect(),
            schedule: sp_svc.as_ref().map(|s| s as &dyn ScheduleSource),
            list: Some(&syncer),
            follow: Some(&follow),
            hooks: None,
            // Go's manager falls back to the embedded snapshot: the fake nyaa has no file.
            relations: Some(Arc::new(
                mimamori_core::relations::Table::embedded()
                    .map_err(|e| format!("relations: {e}"))?,
            )),
            preferences: prefs,
            gates,
            planner: planner_opts,
            free,
            now: clock.now_fn(),
        });

        let w = World {
            qbit: &qbit,
            nyaa: &nyaa_state,
            subsplease: &sp_state,
            list: &list,
            catalog: &catalog,
            clock: &clock,
            stash: tmp.0.join("stash"),
            library,
            manual: &manual,
        };
        for (i, step) in s.steps.iter().enumerate() {
            let name = if step.name.is_empty() {
                format!("step{}", i + 1)
            } else {
                step.name.clone()
            };
            let prefix = format!("{} step {} ({name})", s.name, i + 1);
            let fails = match w.step(&mut orc, &mut st, step) {
                Ok(f) => f,
                Err(e) => vec![e],
            };
            if !fails.is_empty() {
                return Ok(fails.iter().map(|f| format!("{prefix}: {f}")).collect());
            }
        }
        Ok(Vec::new())
    }

    /// Go `runStep`: the world changes in Go's order, the run, the checks. `Err` is a fatal
    /// failure (Go `t.Fatal`); the `Ok` list the failed checks (Go `t.Errorf`).
    fn step(
        &self,
        orc: &mut Orchestrator<'_>,
        st: &mut Store,
        step: &Step,
    ) -> Result<Vec<String>, String> {
        if !step.advance.is_empty() {
            self.clock.advance(duration(&step.advance)?);
        }
        self.qbit.settle_adds(&self.feeds());
        self.change_sources(step);
        {
            let feeds = self.feeds();
            for sub in &step.del_qbit {
                let it = world::find(&feeds, sub)
                    .ok_or_else(|| format!("del_qbit {sub:?} matches no feed"))?;
                self.qbit.engine.delete(&it.hash);
            }
            for tr in &step.set_qbit {
                self.qbit.upsert(tr, &feeds)?;
            }
        }
        if let Some(entries) = &step.set_anilist {
            self.list
                .0
                .replace(world::fake_list(self.catalog, entries, false)?);
        }
        // Every list call fails for the step; the list comes back after it.
        let up = if step.anilist_down {
            Some(
                self.list
                    .0
                    .replace(world::fake_list(self.catalog, &[], true)?),
            )
        } else {
            None
        };
        world::write_library(&self.library, &step.add_library)?;
        for f in &step.del_library {
            let p = self.library.join(f);
            let gone = if p.is_dir() {
                std::fs::remove_dir(&p)
            } else {
                std::fs::remove_file(&p)
            };
            gone.map_err(|e| format!("{}: {e}", p.display()))?;
        }
        if step.unmount_library {
            ledger::move_entries(&self.library, &self.stash)?;
        }
        if step.remount_library {
            ledger::move_entries(&self.stash, &self.library)?;
        }
        ledger::confirm_removal(st, &step.confirm_removal)?;
        // Go `resetStep`.
        self.qbit.engine.take_calls();
        self.nyaa
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .requests = 0;
        self.subsplease
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .requests = 0;
        let ops = [
            crate::common::engine_fake::Op::Add,
            crate::common::engine_fake::Op::List,
            crate::common::engine_fake::Op::Remove,
            crate::common::engine_fake::Op::Pause,
            crate::common::engine_fake::Op::Resume,
        ];
        if step.qbit_down {
            for op in ops {
                self.qbit
                    .engine
                    .fail(op, Some("qBittorrent: HTTP 503: down".to_owned()));
            }
        }
        // The user's actions, in Go's order, after `resetStep`: so the engine calls of an
        // approval or a grab count for the step.
        let acted = self.act(st, step);
        // Go's fake qBittorrent lists a torrent as downloading from its add on: an approved
        // or grabbed release is so for this step's run already.
        self.qbit.settle_adds(&self.feeds());
        let res = match &acted {
            Ok(_) if step.kind == "manual" => Ok(empty_result()),
            Ok(_) => step_options(step).map(|o| orc.run(st, &o)),
            Err(e) => Err(e.clone()),
        };
        let calls = self.qbit.engine.take_calls();
        if step.qbit_down {
            for op in ops {
                self.qbit.engine.fail(op, None);
            }
        }
        if let Some(l) = up {
            self.list.0.replace(l);
        }
        let manual = acted?;
        let res = res?;
        let mut fails = checks::check(self, st, &res, &calls, step)?;
        queue::check_manual(&manual, step, &mut fails);
        if !fails.is_empty() {
            fails.push(format!("--- run output ---\n{}", describe(&res)));
        }
        Ok(fails)
    }

    /// The step's feeds and outages of nyaa and `SubsPlease` (new items go first).
    fn change_sources(&self, step: &Step) {
        {
            let mut n = self.nyaa.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(f) = &step.set_feeds {
                n.feeds = world::expand(f);
            }
            let mut feeds = world::expand(&step.add_feeds);
            feeds.append(&mut n.feeds);
            n.feeds = feeds;
            n.down = step.nyaa_down;
        }
        let mut sp = self
            .subsplease
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut feeds = world::expand(&step.add_subsplease);
        feeds.append(&mut sp.feeds);
        sp.feeds = feeds;
        sp.down = step.subsplease_down;
    }

    /// Go `runStep` from `set_ledger` to `runManual`: the user's ledger moves, the ask-list
    /// decisions (approvals first), then the manual pin, search and grab.
    fn act(&self, st: &mut Store, step: &Step) -> Result<queue::Manual, String> {
        let now = self.clock.get();
        ledger::set_ledger(st, &step.set_ledger, now)?;
        if let Some(m) = &step.set_series_gates {
            ledger::set_series_gates(st, m, now)?;
        }
        queue::decide(self, st, &step.approve, true)?;
        queue::decide(self, st, &step.reject, false)?;
        queue::run(self, st, step)
    }
}

/// The steps of a run, its plan and its dispatch (Go `describe`).
fn describe(r: &RunResult) -> String {
    let mut out = String::new();
    for s in &r.stats.steps {
        let _ = writeln!(out, "{} {}: {} {}", s.name, s.status, s.summary, s.error);
    }
    if let Some(p) = &r.plan {
        for pk in &p.picks {
            let _ = writeln!(
                out,
                "pick series {} episodes {:?} batch={} {}",
                pk.series_id, pk.episodes, pk.batch, pk.release.title
            );
        }
        for u in &p.unresolved {
            let _ = writeln!(
                out,
                "unresolved series {} episodes {:?}: {}",
                u.series_id, u.episodes, u.reason
            );
        }
    }
    if let Some(d) = &r.dispatch {
        for e in &d.entries {
            let _ = writeln!(
                out,
                "dispatch {} {} {:?}",
                e.action.as_str(),
                e.title,
                e.err
            );
        }
    }
    if let Some(e) = &r.error {
        let _ = writeln!(out, "error: {e}");
    }
    out
}
