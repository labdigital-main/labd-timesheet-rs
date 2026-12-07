//! Loading the config and connecting, shared by the terminal UI and the window.

use crate::api::{Backend, FakeBackend, HttpBackend};
use crate::app::App;
use crate::cache::Cache;
use crate::config::Config;
use crate::runtime::Runtime;
use anyhow::Result;

pub enum Conn {
    Demo(FakeBackend),
    Http(Box<HttpBackend>),
}

pub struct Loaded {
    pub cfg: Config,
    pub conn: Conn,
    pub cache: Cache,
    pub demo: bool,
    pub dry_run: bool,
}

/// Read `~/.timesheet` (adding missing defaults, except in dry-run) and set up
/// the Simplicate connection. Doesn't log in yet.
pub fn load(demo: bool, dry_run: bool) -> Result<Loaded> {
    if demo {
        let cfg = Config::default();
        return Ok(Loaded { cfg, conn: Conn::Demo(FakeBackend::demo()), cache: Cache::load(None), demo, dry_run });
    }
    let mut cfg = Config::load()?;
    if !dry_run && let Err(e) = cfg.add_default_jira_url().and_then(|_| cfg.add_default_outlook()) {
        eprintln!("timesheet: could not add defaults to ~/.timesheet: {e:#}");
    }
    let backend = HttpBackend::new(cfg.clone(), dry_run)?;
    Ok(Loaded { cfg, conn: Conn::Http(Box::new(backend)), cache: Cache::load(Some(Cache::default_path())), demo, dry_run })
}

impl Loaded {
    pub fn backend(self) -> (Config, Box<dyn Backend>, Cache, bool, bool) {
        let b: Box<dyn Backend> = match self.conn {
            Conn::Demo(b) => Box::new(b),
            Conn::Http(b) => b,
        };
        (self.cfg, b, self.cache, self.demo, self.dry_run)
    }

    /// The app and its background threads.
    pub fn start(self) -> (App, Runtime) {
        let (cfg, backend, mut cache, demo, dry_run) = self.backend();
        if dry_run {
            cache.detach();
        }
        let mut app = App::new(cfg.clone(), cache, chrono::Local::now().date_naive());
        app.dry_run = dry_run;
        let saved = crate::settings::load();
        app.language = saved.language;
        app.use_settings(saved);
        let rt = Runtime::start(&mut app, backend, cfg, demo, dry_run);
        (app, rt)
    }
}
