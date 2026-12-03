//! What the device does with what it hears: track connectivity and report sensor readings.
//!
//! `App` owns the device's state, and `app_task` is the only place it changes. `run` dispatches
//! topic updates to their handlers. Delivery runs separately: submitting a reading never
//! waits for the network, so a stalled request can't block Wi-Fi or sensor updates.

use embassy_futures::select::{Either, select};
use embassy_time::Instant;

use crate::{
    env_pro::{self, EnvData},
    report,
    wifi::{self, WifiState},
};

#[embassy_executor::task]
pub async fn app_task() {
    let mut app = App::new();

    loop {
        app.run().await;
    }
}

struct App {
    env: env_pro::Subscription,
    wifi: wifi::Subscription,
    latest: Option<(EnvData, Instant)>,
    ssid: Option<&'static str>,
}

impl App {
    fn new() -> Self {
        Self {
            env: env_pro::subscribe(),
            wifi: wifi::subscribe(),
            latest: None,
            ssid: None,
        }
    }

    async fn run(&mut self) {
        let event = select(self.wifi.changed(), self.env.changed()).await;
        let now = Instant::now();

        match event {
            Either::First(state) => self.on_wifi(state),
            Either::Second(reading) => self.on_env(reading, now),
        }
    }

    fn on_wifi(&mut self, state: WifiState) {
        let WifiState::Connected { ssid, .. } = state else {
            self.ssid = None;
            return;
        };

        self.ssid = Some(ssid);
    }

    fn on_env(&mut self, env: EnvData, now: Instant) {
        self.latest = Some((env, now));
        report::submit(env);
    }
}
