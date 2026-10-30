//! What the chip does after a panic: deep sleep with no wake source, until it is power-cycled.
//!
//! `esp-backtrace` prints the panic, then calls [`custom_halt`] (its `custom-halt` feature). Its
//! stock halt spins with interrupts off at full clock, the radio left as it was, so a crashed
//! board drew more than a working one. Deep sleep powers down the CPU and the modem instead.
//!
//! A dead board stays dead rather than restarting into the same fault. The silence is the
//! signal: the Telegram heartbeat and the brdtv reports stop. On a computer, the USB serial port
//! drops with the chip; replug to flash again.

use esp_hal::{peripherals::LPWR, rtc_cntl::Rtc};

#[unsafe(no_mangle)]
fn custom_halt() -> ! {
    // Never released: nothing else may run while the chip powers down.
    unsafe { critical_section::acquire() };

    // The panic can strike anywhere, so whoever owned `LPWR` is not coming back for it.
    let lpwr = unsafe { LPWR::steal() };

    Rtc::new(lpwr).sleep_deep(&[])
}
