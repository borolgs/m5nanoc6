# M5NanoC6

A room sensor on the [M5Stack NanoC6 Dev Kit](https://docs.m5stack.com/en/core/M5NanoC6)
(ESP32-C6). It polls temperature, humidity, pressure, and gas resistance from an ENV-Pro
(BME688) unit and POSTs the readings as JSON to the configured endpoint.

`no_std` Rust on `esp-hal` + `embassy`, with `esp-radio` for Wi-Fi.

# Quickstart

```bash
# Configure Wi-Fi, REPORT_URL, and REPORT_TOKEN in .env before building.
cp .env.example .env

cargo check
cargo run
```

`cargo run` flashes the connected board via `espflash` and opens the serial monitor.

Set `WIFI_CREDS`, `REPORT_URL`, and `REPORT_TOKEN` in `.env`; see `.env.example` for the
format. Point `REPORT_URL` at your server's ingest endpoint and use a bearer token it accepts.
Leave either reporting setting empty to disable delivery.

Sampling runs every 300 seconds by default. Change `ENV_SAMPLE_SEC` in `.cargo/config.toml`;
the sensor retry interval and heater seed live there too.

## Current limitations

- No local history. While Wi-Fi is down, only the latest reading is kept and sent once the
  link returns.
- Failed requests are logged and dropped, without retries.
- Both `http://` and `https://` URLs work; HTTPS requires TLS 1.3.
- Certificate verification is disabled, so HTTPS doesn't authenticate the server. An active
  network attacker can steal the bearer token. Use only on a trusted network.

# Server side

The firmware only sends readings. Your server handles storage, analysis, and alerts.

## Request

For example, with `REPORT_URL=https://example.com/readings`, in Hurl format:

```hurl
POST https://example.com/readings
Authorization: Bearer {{REPORT_TOKEN}}
Content-Type: application/json
Connection: close

{
  "temperature": 21.50,
  "humidity": 40.10,
  "pressure": 1001.20,
  "gas_resistance": 12345.00
}
```

Units are °C, %RH, hPa, and Ω, respectively. Any field can be `null` when the value isn't
available or finite. There's no timestamp in the payload; record the arrival time on the
server. The URL identifies the sensor.

Home Assistant at home:

![Example dashboard with current sensor readings and a seven-day temperature chart](docs/images/server-ui.png)

# License

[MIT](LICENSE)
