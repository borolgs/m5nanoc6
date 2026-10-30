//! What the device does with what it hears: the alarm thresholds, the heartbeat schedule, the
//! wording of every message.
//!
//! [`App`] is the device's state, and `app_task` the only place it changes. Delivery is none of
//! its business: this task only drops a [`Notification`] in the outbox, so a send that parks for
//! half a minute cannot make it miss a reading.

use alloc::{format, string::String};
use core::future::pending;

use embassy_futures::select::{Either3, select3};
use embassy_time::{Duration, Instant, Timer};

use crate::{
    config,
    env_pro::{self, EnvData},
    telegram::{self, Notification},
    wifi::{self, WifiState},
};

#[embassy_executor::task]
pub async fn app_task() {
    let mut app = App::new();

    loop {
        app.run().await;
    }
}

/// Readings in a row that can go missing before the sensor counts as gone.
const MISSED_SAMPLES: u32 = 3;

/// How often a heartbeat due with no link looks for one, instead of spending its interval.
const LINK_RETRY: Duration = Duration::from_secs(60);

struct App {
    config: &'static config::Config,
    env: env_pro::Subscription,
    wifi: wifi::Subscription,
    boot: Instant,
    latest: Option<(EnvData, Instant)>,
    ssid: Option<&'static str>,
    announced: bool,
    cold: bool,
    last_flip: Option<Instant>,
    last_alarm: Instant,
    next_heartbeat: Option<Instant>,
}

impl App {
    fn new() -> Self {
        let boot = Instant::now();
        let config = config::config();

        log::info!(
            "Alarm below {:.1}C, clears at {:.1}C",
            config.tg_min_c,
            config.tg_clear_c
        );

        Self {
            config,
            env: env_pro::subscribe(),
            wifi: wifi::subscribe(),
            boot,
            latest: None,
            ssid: None,
            announced: false,
            cold: false,
            last_flip: None,
            last_alarm: boot,
            next_heartbeat: config.tg_heartbeat.map(|every| boot + every),
        }
    }

    async fn run(&mut self) {
        let deadline = self.deadline();
        let event = select3(
            self.wifi.changed(),
            self.env.changed(),
            sleep_until(deadline),
        )
        .await;

        let now = Instant::now();

        match event {
            Either3::First(state) => self.on_wifi(state, now),
            Either3::Second(reading) => self.on_env(reading, now),
            Either3::Third(()) => self.on_timeout(now),
        }
    }

    /// One line on the first connection after boot, so a reboot loop shows up in the chat.
    fn on_wifi(&mut self, state: WifiState, now: Instant) {
        let WifiState::Connected { ssid, .. } = state else {
            // Or the next heartbeat would name a network the device has left.
            self.ssid = None;
            return;
        };

        self.ssid = Some(ssid);

        if self.announced {
            return;
        }
        self.announced = true;

        let text = format!("{} started", env!("CARGO_PKG_NAME"));

        self.notify(Notification::info(text), now);
    }

    fn on_env(&mut self, env: EnvData, now: Instant) {
        self.latest = Some((env, now));

        let crossed = if self.cold {
            env.temperature > self.config.tg_clear_c
        } else {
            env.temperature < self.config.tg_min_c
        };

        // Only a recovery dwells: delaying an alarm would lose a short excursion, not space it.
        let dwelling = self.cold
            && self
                .config
                .tg_dwell
                .zip(self.last_flip)
                .is_some_and(|(dwell, at)| now < at + dwell);

        if !crossed || dwelling {
            return;
        }

        self.cold = !self.cold;
        self.last_flip = Some(now);
        self.last_alarm = now;

        let text = if self.cold {
            self.alarm_text(&env)
        } else {
            format!(
                "Recovered: {:.1}C, back above {:.1}C",
                env.temperature, self.config.tg_clear_c
            )
        };

        self.notify(Notification::alarm(text), now);
    }

    /// When the next message comes due with no event to prompt it.
    fn deadline(&self) -> Option<Instant> {
        let repeat = match (self.cold, self.config.tg_repeat) {
            (true, Some(every)) => Some(self.last_alarm + every),
            _ => None,
        };

        [self.next_heartbeat, repeat].into_iter().flatten().min()
    }

    fn on_timeout(&mut self, now: Instant) {
        if self.cold
            && let Some(every) = self.config.tg_repeat
            && now >= self.last_alarm + every
        {
            self.last_alarm = now;

            // No elapsed span: a loud message waits for the link and would read as current.
            let text = match self.reading(now) {
                Some(env) => self.alarm_text(&env),
                None => format!(
                    "ALARM: still below the {:.1}C threshold, and the sensor has gone quiet",
                    self.config.tg_min_c
                ),
            };

            self.notify(Notification::alarm(text), now);

            return;
        }

        if self.next_heartbeat.is_some_and(|due| now >= due) {
            // Proof of life only counts when it lands, and nothing lands without a link.
            if self.ssid.is_none() {
                self.next_heartbeat = Some(now + LINK_RETRY);
                return;
            }

            let message = match self.reading(now) {
                Some(env) => Notification::perishable(self.heartbeat_text(&env, now)),
                // No reading means no alarm can fire, which is worth waking someone for.
                None => Notification::alarm(format!(
                    "ALARM: no sensor reading for over {} minutes",
                    self.sensor_timeout().as_secs() / 60
                )),
            };

            self.notify(message, now);
        }
    }

    /// Every message is proof of life, so the heartbeat is due again from here.
    fn notify(&mut self, message: Notification, now: Instant) {
        if let Some(every) = self.config.tg_heartbeat {
            self.next_heartbeat = Some(now + every);
        }

        telegram::notify(message);
    }

    fn reading(&self, now: Instant) -> Option<EnvData> {
        self.latest
            .filter(|(_, at)| now < *at + self.sensor_timeout())
            .map(|(env, _)| env)
    }

    fn sensor_timeout(&self) -> Duration {
        self.config.env_sample * MISSED_SAMPLES
    }

    fn alarm_text(&self, env: &EnvData) -> String {
        format!(
            "ALARM: {:.1}C is below the {:.1}C threshold ({:.0}%RH, {:.0}hPa)",
            env.temperature, self.config.tg_min_c, env.humidity, env.pressure
        )
    }

    fn heartbeat_text(&self, env: &EnvData, now: Instant) -> String {
        let wifi = self.ssid.map(|ssid| format!(", wifi {ssid}"));

        format!(
            "alive - {:.1}C, {:.0}%RH, {:.0}hPa, up {}{}",
            env.temperature,
            env.humidity,
            env.pressure,
            hhmm(now - self.boot),
            wifi.unwrap_or_default()
        )
    }
}

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => Timer::at(deadline).await,
        None => pending().await,
    }
}

fn hhmm(span: Duration) -> String {
    let secs = span.as_secs();
    format!("{}h{:02}m", secs / 3600, (secs % 3600) / 60)
}
