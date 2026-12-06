//! Every service of the running app, created once at startup and shared (Arc<App>).

use crate::core::config::ConfigStore;
use crate::core::images::ImageStore;
use crate::core::pairing::PairingService;
use crate::core::paths::AppPaths;
use crate::core::secrets::SecretStore;
use crate::core::security::SecurityStore;
use crate::core::templating::Templating;
use crate::core::toggles::ToggleStore;
use crate::live::LiveService;
use crate::live::automations::AutomationEngine;
use crate::live::conditions::Conditions;
use crate::live::http::{HttpEngine, HttpPoller};
use crate::live::obs::ObsClient;
use crate::live::slider::SliderControl;
use crate::live::discord::Discord;
use crate::live::lightroom::Lightroom;
use crate::live::slobs::Slobs;
use crate::live::soundboard::SoundBoard;
use crate::plugins::PluginHost;
use crate::core::updater::Updater;
use crate::live::streamlabs::Streamlabs;
use crate::live::twitch::Twitch;
use crate::live::weather::WeatherService;
use crate::web::hub::Hub;
use std::sync::Arc;
use std::sync::atomic::AtomicU16;

pub struct App {
    pub paths: AppPaths,
    pub config: Arc<ConfigStore>,
    pub security: Arc<SecurityStore>,
    pub pairing: Arc<PairingService>,
    pub toggles: Arc<ToggleStore>,
    pub secrets: Arc<SecretStore>,
    pub live: Arc<LiveService>,
    pub templating: Arc<Templating>,
    pub http: Arc<HttpEngine>,
    pub poller: Arc<HttpPoller>,
    pub weather: Arc<WeatherService>,
    pub obs: Arc<ObsClient>,
    pub twitch: Arc<Twitch>,
    pub slobs: Arc<Slobs>,
    pub streamlabs: Arc<Streamlabs>,
    pub discord: Arc<Discord>,
    pub lightroom: Arc<Lightroom>,
    pub sound: Arc<SoundBoard>,
    pub plugins: Arc<PluginHost>,
    pub updater: Arc<Updater>,
    pub sliders: Arc<SliderControl>,
    pub conditions: Arc<Conditions>,
    pub automations: Arc<AutomationEngine>,
    pub images: ImageStore,
    pub hub: Arc<Hub>,
    pub mcp: crate::mcp::Mcp,
    pub port: AtomicU16,
    pub dev: bool,
}

impl App {
    pub fn build(paths: AppPaths) -> Arc<Self> {
        let config = Arc::new(ConfigStore::load(&paths));
        crate::core::i18n::init(config.setting("language").as_str());
        let security = Arc::new(SecurityStore::load(&paths));
        let toggles = Arc::new(ToggleStore::load(&paths));
        let secrets = Arc::new(SecretStore::new(config.clone()));
        let live = LiveService::new(&paths);
        let templating = Arc::new(Templating { state: live.state.clone(), secrets: secrets.clone(), config: config.clone() });
        let http = Arc::new(HttpEngine::new(templating.clone()));
        let poller = HttpPoller::new(live.clone(), http.clone());
        let weather = WeatherService::new(live.clone());
        let obs = ObsClient::new(config.clone(), live.clone(), secrets.clone());
        let twitch = Twitch::new(config.clone(), secrets.clone(), live.clone());
        let slobs = Slobs::new(config.clone(), secrets.clone(), live.clone());
        let streamlabs = Streamlabs::new(config.clone(), secrets.clone(), live.clone());
        let discord = Discord::new(config.clone(), secrets.clone(), live.clone());
        let lightroom = Lightroom::new(live.clone());
        let sound = SoundBoard::new(config.clone());
        let plugins = PluginHost::new(&paths.root, live.clone(), config.clone(), secrets.clone());
        let sliders = SliderControl::new(live.clone(), lightroom.clone());
        let conditions = Arc::new(Conditions::new(live.clone(), toggles.clone()));
        let images = ImageStore::new(paths.images_dir());
        let port = AtomicU16::new(config.port());
        let mcp = crate::mcp::Mcp::new(&paths.root);
        Arc::new(Self {
            paths,
            config,
            security,
            pairing: Arc::new(PairingService::default()),
            toggles,
            secrets,
            live,
            templating,
            http,
            poller,
            weather,
            obs,
            twitch,
            slobs,
            streamlabs,
            discord,
            lightroom,
            sound,
            plugins,
            updater: Updater::new(),
            sliders,
            conditions,
            automations: AutomationEngine::new(),
            images,
            hub: Hub::new(),
            mcp,
            port,
            dev: std::env::var("PADNOOK_DEV").as_deref() == Ok("1"),
        })
    }

    pub fn port(&self) -> u16 {
        self.port.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Wires the services together and starts their loops (inside the tokio runtime).
    pub fn start(self: &Arc<Self>) {
        // Configuration changes: which live sources / HTTP keys are in use.
        {
            let me = Arc::downgrade(self);
            self.config.profiles_changed.subscribe(move |_| {
                if let Some(app) = me.upgrade() {
                    app.live.rescan(&app.config);
                    app.poller.rescan(&app.config);
                }
            });
        }
        {
            let me = Arc::downgrade(self);
            self.live.referenced_changed.subscribe(move |set| {
                if let Some(app) = me.upgrade() {
                    app.weather.set_referenced(set);
                    let obs = app.obs.clone();
                    tokio::spawn(async move { obs.refresh_mutes().await });
                    app.slobs.referenced_changed();
                    app.lightroom.send_watch();
                }
            });
        }
        {
            let me = Arc::downgrade(self);
            self.live.state.variable_changed.subscribe(move |_| {
                if let Some(app) = me.upgrade() {
                    app.automations.kick();
                }
            });
        }
        {
            let me = Arc::downgrade(self);
            self.twitch.events.subscribe(move |ev| {
                if let Some(app) = me.upgrade() {
                    crate::live::events::handle(&app, ev, &app.twitch.rules());
                }
            });
            let me = Arc::downgrade(self);
            self.streamlabs.events.subscribe(move |ev| {
                if let Some(app) = me.upgrade() {
                    crate::live::events::handle(&app, ev, &app.streamlabs.rules());
                }
            });
        }
        // MCP turned on by hand in config.json: the bridge needs the token.
        if crate::mcp::enabled(&self.config) && crate::mcp::token::read(&self.paths.root).is_none() {
            crate::mcp::token::regenerate(&self.paths.root);
        }
        self.hub.attach(self);
        self.live.rescan(&self.config);
        self.poller.rescan(&self.config);
        self.live.start();
        self.weather.start();
        self.poller.start();
        self.obs.start();
        self.twitch.start();
        self.slobs.start();
        self.streamlabs.start();
        self.discord.start();
        self.lightroom.start();
        self.sound.start();
        {
            let me = Arc::downgrade(self);
            self.plugins.reloaded.subscribe(move |_| {
                if let Some(app) = me.upgrade() {
                    app.hub.plugins_changed(app.plugins.describe());
                }
            });
        }
        self.plugins.start();
        self.automations.start(self);
    }

    pub fn flush_all(&self) {
        self.plugins.shutdown();
        self.config.flush();
        self.security.flush();
    }
}
