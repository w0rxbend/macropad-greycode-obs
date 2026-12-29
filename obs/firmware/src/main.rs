//! `greycode-obs-fw`: Dedicated OBS Studio Broadcast Controller firmware for Greycode Rev 1 (RP2040).
//!
//! Hardware contract: `../../board.toml` (verified via `obs/tools/check_obs_pins.py`).
//! - Single Vendor Raw HID interface (`1209:0002`, `0xFF60`/`0x61`, 64-byte IN & OUT, 1 ms poll).
//! - 9x direct MX keys (`GP2..=GP10`) + EC11 rotary encoder (`GP11..=GP13`).
//! - 15x SK6812 RGB LEDs (`GP16`, PIO0 SM0 + DMA, 60 Hz, hard cap `<=160` + `320 mA` clamp).
//! - 1.3" SH1106 128x64 OLED (`I2C1` `GP14`/`GP15` @ 400 kHz, addr `0x3C`, +2 col offset, fault-isolated).

#![no_std]
#![no_main]

mod board;
mod input;
mod leds;
mod oled;
mod state;
mod usb_hid;

use cortex_m_rt as _;
use embassy_executor::Spawner;
use embassy_rp::bind_interrupts;
use embassy_rp::gpio::{Input, Pull};
use embassy_rp::i2c::{Config as I2cConfig, I2c, InterruptHandler as I2cInterruptHandler};
use embassy_rp::peripherals::{DMA_CH0, I2C1, PIO0, USB};
use embassy_rp::pio::{InterruptHandler as PioInterruptHandler, Pio};
use embassy_rp::usb::{Driver as UsbDriver, InterruptHandler as UsbInterruptHandler};
use embassy_time::Timer;
use panic_halt as _;

use crate::board::OLED_I2C_FREQ_HZ;
use crate::input::{check_bootmagic_key1, input_scan_task, InputPins};
use crate::leds::{led_task, Sk6812Driver};
use crate::oled::oled_task;
use crate::state::{mark_oled_dirty, now_ms, APP_STATE, BOOTLOADER_SIGNAL};
use crate::usb_hid::{
    build_usb_hid, read_flash_serial_and_nonce, usb_device_task, usb_rx_task, usb_tx_task,
};

/// RP2040 second-stage QSPI flash bootloader (`W25Q128JVSIQ` / `W25Q080` compatible).
/// Placed explicitly in `.boot2` while `embassy-rp` is built with `boot2-none` to prevent duplicates.
#[link_section = ".boot2"]
#[used]
pub static BOOT2: [u8; 256] = rp2040_boot2::BOOT_LOADER_W25Q080;

bind_interrupts!(struct Irqs {
    USBCTRL_IRQ => UsbInterruptHandler<USB>;
    I2C1_IRQ => I2cInterruptHandler<I2C1>;
    PIO0_IRQ_0 => PioInterruptHandler<PIO0>;
    DMA_IRQ_0 => embassy_rp::dma::InterruptHandler<DMA_CH0>;
});

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let p = embassy_rp::init(Default::default());

    // 1. Brick-proof Key-1 (GP2) startup bootmagic check (50 ms low -> ROM USB bootloader).
    let key1 = check_bootmagic_key1(p.PIN_2).await;

    // 2. Read unique 64-bit W25Q128JVSIQ flash UID for USB serial string & boot nonce.
    let (serial_str, boot_nonce) = read_flash_serial_and_nonce(p.FLASH);
    let startup_ms = now_ms();
    APP_STATE.lock(|cell| {
        let mut s = cell.borrow_mut();
        s.boot_nonce = boot_nonce;
        s.record_activity(startup_ms);
    });

    // 3. Configure single Vendor Raw HID USB device (1209:0002, zero keyboard/mouse/CDC).
    let usb_driver = UsbDriver::new(p.USB, Irqs);
    let (usb_dev, hid_reader, hid_writer) = build_usb_hid(usb_driver, serial_str);

    // 4. Configure PIO0 SM0 + DMA_CH0 SK6812 RGB LED driver on GP16.
    let Pio {
        mut common, sm0, ..
    } = Pio::new(p.PIO0, Irqs);
    let led_prg = Sk6812Driver::<PIO0, 0>::load_program(&mut common);
    let led_driver = Sk6812Driver::new(&mut common, sm0, p.DMA_CH0, Irqs, p.PIN_16, &led_prg);

    // 5. Configure fault-isolated async I2C1 OLED bus on GP14 (SDA) / GP15 (SCL) @ 400 kHz.
    let mut i2c_cfg = I2cConfig::default();
    i2c_cfg.frequency = OLED_I2C_FREQ_HZ;
    // PCB provides external 4.7 kOhm pull-ups R7/R8.
    i2c_cfg.sda_pullup = false;
    i2c_cfg.scl_pullup = false;
    let i2c1 = I2c::new_async(p.I2C1, p.PIN_15, p.PIN_14, Irqs, i2c_cfg);

    // 6. Configure direct active-low MX keys (GP2..=GP10) and EC11 encoder (GP11..=GP13).
    let input_pins = InputPins {
        keys: [
            key1,
            Input::new(p.PIN_3, Pull::Up),
            Input::new(p.PIN_4, Pull::Up),
            Input::new(p.PIN_5, Pull::Up),
            Input::new(p.PIN_6, Pull::Up),
            Input::new(p.PIN_7, Pull::Up),
            Input::new(p.PIN_8, Pull::Up),
            Input::new(p.PIN_9, Pull::Up),
            Input::new(p.PIN_10, Pull::Up),
        ],
        enc_push: Input::new(p.PIN_11, Pull::Up),
        enc_a: Input::new(p.PIN_12, Pull::Up),
        enc_b: Input::new(p.PIN_13, Pull::Up),
    };

    // 7. Spawn all concurrent firmware tasks.
    spawner.spawn(usb_device_task(usb_dev).unwrap());
    spawner.spawn(usb_rx_task(hid_reader).unwrap());
    spawner.spawn(usb_tx_task(hid_writer).unwrap());
    spawner.spawn(input_scan_task(input_pins).unwrap());
    spawner.spawn(led_task(led_driver).unwrap());
    spawner.spawn(oled_task(i2c1).unwrap());

    // 8. Coordinate graceful bootloader entry when requested via HID 0x0D or Offline Menu.
    BOOTLOADER_SIGNAL.wait().await;
    mark_oled_dirty();
    // Allow LED task (>=1 frame @ 60 Hz) to blank all 15 LEDs and OLED task (>=1 flush @ 30 Hz
    // + 50 ms settle) to paint `"BOOTLOADER..."` before resetting into RP2040 ROM USB boot.
    Timer::after_millis(100).await;
    cortex_m::interrupt::disable();
    embassy_rp::rom_data::reset_to_usb_boot(0, 0);
    #[allow(clippy::empty_loop)]
    loop {}
}
