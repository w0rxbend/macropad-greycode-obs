//! Fault-isolated async SH1106 128x64 I2C1 OLED driver (`GP14` SDA / `GP15` SCL @ 400 kHz).
//!
//! - Uses SH1106 +2 column offset (explicitly clears hidden columns `0, 1, 130, 131` on init).
//! - Dual 1,024 B framebuffer + shadow buffer with 30 Hz dirty-page flush.
//! - Every I2C transaction has a 20 ms timeout; if absent (NACK/timeout), transitions cleanly
//!   to `Absent` and retries every 2 s without ever stalling USB, keys, or LEDs.
//! - Implements Q5 OLED burn-in protection (dim/sleep ONLY while IDLE/Offline; never while LIVE/REC).

pub mod font;
pub mod menu;
pub mod render;

use embassy_futures::select::{select, Either};
use embassy_rp::i2c::{Async, I2c};
use embassy_rp::peripherals::I2C1;
use embassy_time::{with_timeout, Duration, Timer};
use embedded_hal_async::i2c::I2c as AsyncI2c;
use greycode_obs_protocol::DeviceConfigFlags;

use crate::board::{OLED_COL_OFFSET, OLED_I2C_ADDR, OLED_PAGES, OLED_WIDTH};
use crate::oled::render::{render_ui, Framebuffer};
use crate::state::{now_ms, OledPowerMode, APP_STATE, OLED_DIRTY};

const I2C_TIMEOUT: Duration = Duration::from_millis(20);
const RETRY_INTERVAL_MS: u64 = 2_000;
const FRAME_INTERVAL_MS: u64 = 33; // ~30 Hz max refresh

#[derive(Copy, Clone, Eq, PartialEq)]
enum OledState {
    Absent {
        next_retry_ms: u64,
    },
    Ready {
        panel_on: bool,
        contrast: u8,
        flipped: bool,
    },
}

async fn i2c_write_cmd(i2c: &mut I2c<'static, I2C1, Async>, cmds: &[u8]) -> Result<(), ()> {
    // Prefix with control byte 0x00 (command stream).
    let mut buf = [0u8; 32];
    if cmds.len() + 1 > buf.len() {
        return Err(());
    }
    buf[0] = 0x00;
    buf[1..1 + cmds.len()].copy_from_slice(cmds);

    match with_timeout(
        I2C_TIMEOUT,
        i2c.write(OLED_I2C_ADDR, &buf[..1 + cmds.len()]),
    )
    .await
    {
        Ok(Ok(())) => Ok(()),
        _ => Err(()),
    }
}

async fn i2c_write_data(i2c: &mut I2c<'static, I2C1, Async>, data: &[u8]) -> Result<(), ()> {
    let mut buf = [0u8; 133];
    if data.len() + 1 > buf.len() {
        return Err(());
    }
    buf[0] = 0x40; // Co=0, D/C#=1 (GDDRAM data stream)
    buf[1..1 + data.len()].copy_from_slice(data);

    match with_timeout(
        I2C_TIMEOUT,
        i2c.write(OLED_I2C_ADDR, &buf[..1 + data.len()]),
    )
    .await
    {
        Ok(Ok(())) => Ok(()),
        _ => Err(()),
    }
}

/// Initialize SH1106 panel and explicitly clear all 132 GDDRAM columns (including hidden 0, 1, 130, 131).
async fn init_sh1106(
    i2c: &mut I2c<'static, I2C1, Async>,
    contrast: u8,
    flipped: bool,
) -> Result<(), ()> {
    let seg_remap = if flipped { 0xA0 } else { 0xA1 };
    let com_scan = if flipped { 0xC0 } else { 0xC8 };

    let init_cmds: [u8; 25] = [
        0xAE, // Display OFF
        0xD5, 0x80, // Display clock divide ratio / oscillator frequency
        0xA8, 0x3F, // Multiplex ratio = 64
        0xD3, 0x00, // Display offset = 0
        0x40, // Display start line = 0
        0xAD, 0x8B,      // DC-DC converter ON
        0x32,      // Charge pump voltage 8.0V
        seg_remap, // Segment remap
        com_scan,  // COM output scan direction
        0xDA, 0x12, // COM pins hardware configuration
        0x81, contrast, // Contrast control
        0xD9, 0x22, // Pre-charge period
        0xDB, 0x35, // VCOMH deselect level
        0xA4, // Entire display ON (resume RAM content)
        0xA6, // Normal (non-inverted) display
        0xB0, // Page 0
        0xAF, // Display ON
    ];

    i2c_write_cmd(i2c, &init_cmds).await?;

    // Clear all 132 columns across all 8 pages so hidden columns 0, 1, 130, 131 contain 0x00.
    let zeros = [0u8; 132];
    for page in 0..OLED_PAGES {
        let addr_cmd = [0xB0 | (page as u8), 0x00, 0x10];
        i2c_write_cmd(i2c, &addr_cmd).await?;
        i2c_write_data(i2c, &zeros).await?;
    }

    Ok(())
}

/// Flush a single 128-byte dirty page with the SH1106 +2 column offset.
async fn flush_page(
    i2c: &mut I2c<'static, I2C1, Async>,
    page: usize,
    data: &[u8],
) -> Result<(), ()> {
    let col_low = OLED_COL_OFFSET & 0x0F;
    let col_high = 0x10 | ((OLED_COL_OFFSET >> 4) & 0x0F);
    let cmd = [0xB0 | (page as u8), col_low, col_high];
    i2c_write_cmd(i2c, &cmd).await?;
    i2c_write_data(i2c, data).await
}

/// 30 Hz fault-isolated SH1106 OLED renderer & I2C1 flusher task.
#[embassy_executor::task]
pub async fn oled_task(mut i2c: I2c<'static, I2C1, Async>) -> ! {
    let mut fb = Framebuffer::new();
    let mut shadow = Framebuffer::new();
    let mut force_full_flush = true;
    let mut state = OledState::Absent { next_retry_ms: 0 };

    loop {
        let now = now_ms();

        // Snapshot OLED control properties & render into `fb` under brief critical section.
        let (power_mode, target_contrast, target_flip, defer_flush) = APP_STATE.lock(|cell| {
            let s = cell.borrow();
            let pm = s.oled_power_mode(now);
            let contrast = match pm {
                OledPowerMode::Active => s.oled_contrast,
                OledPowerMode::Dimmed => (s.oled_contrast / 8).max(8),
                OledPowerMode::Sleeping => s.oled_contrast,
            };
            let flip = s.config_flags.contains(DeviceConfigFlags::OLED_FLIP_180);
            let defer = s.is_snapshot_deferring(now) && !s.entering_bootloader;
            if !defer && pm != OledPowerMode::Sleeping {
                render_ui(&mut fb, &s, now);
            }
            (pm, contrast, flip, defer)
        });

        match state {
            OledState::Absent { next_retry_ms } => {
                if now >= next_retry_ms {
                    match init_sh1106(&mut i2c, target_contrast, target_flip).await {
                        Ok(()) => {
                            shadow.clear();
                            force_full_flush = true;
                            state = OledState::Ready {
                                panel_on: true,
                                contrast: target_contrast,
                                flipped: target_flip,
                            };
                            // Immediately fall through to paint first frame on next iteration.
                            continue;
                        }
                        Err(()) => {
                            state = OledState::Absent {
                                next_retry_ms: now.saturating_add(RETRY_INTERVAL_MS),
                            };
                        }
                    }
                }
            }
            OledState::Ready {
                mut panel_on,
                mut contrast,
                mut flipped,
            } => {
                let mut i2c_ok = true;

                // 1. Handle panel sleep/wake (Q5 burn-in protection & USB suspend).
                let want_on = power_mode != OledPowerMode::Sleeping;
                if want_on != panel_on {
                    let cmd = if want_on { [0xAF] } else { [0xAE] };
                    if i2c_write_cmd(&mut i2c, &cmd).await.is_ok() {
                        panel_on = want_on;
                        if panel_on {
                            force_full_flush = true;
                        }
                    } else {
                        i2c_ok = false;
                    }
                }

                // 2. Handle 180-degree display rotation changes.
                if i2c_ok && panel_on && flipped != target_flip {
                    let cmds = if target_flip {
                        [0xA0, 0xC0]
                    } else {
                        [0xA1, 0xC8]
                    };
                    if i2c_write_cmd(&mut i2c, &cmds).await.is_ok() {
                        flipped = target_flip;
                        force_full_flush = true;
                    } else {
                        i2c_ok = false;
                    }
                }

                // 3. Handle contrast updates (including Q5 idle dim/wake).
                if i2c_ok && panel_on && contrast != target_contrast {
                    if i2c_write_cmd(&mut i2c, &[0x81, target_contrast])
                        .await
                        .is_ok()
                    {
                        contrast = target_contrast;
                    } else {
                        i2c_ok = false;
                    }
                }

                // 4. Dirty-page flush at max 30 Hz when panel is on and not deferring snapshot.
                if i2c_ok && panel_on && !defer_flush {
                    for page in 0..OLED_PAGES {
                        let start = page * OLED_WIDTH;
                        let end = start + OLED_WIDTH;
                        if force_full_flush || fb.pages[start..end] != shadow.pages[start..end] {
                            if flush_page(&mut i2c, page, fb.page_slice(page))
                                .await
                                .is_ok()
                            {
                                shadow.pages[start..end].copy_from_slice(&fb.pages[start..end]);
                            } else {
                                i2c_ok = false;
                                break;
                            }
                        }
                    }
                    if i2c_ok {
                        force_full_flush = false;
                    }
                }

                if i2c_ok {
                    state = OledState::Ready {
                        panel_on,
                        contrast,
                        flipped,
                    };
                } else {
                    state = OledState::Absent {
                        next_retry_ms: now.saturating_add(RETRY_INTERVAL_MS),
                    };
                }
            }
        }

        // Wait for either the 30 Hz cadence timer or an immediate dirty signal.
        // Pacing sleep ensures we never exceed 30 Hz I2C traffic even during bursts.
        match select(Timer::after_millis(FRAME_INTERVAL_MS), OLED_DIRTY.wait()).await {
            Either::First(()) => {}
            Either::Second(()) => {
                // Brief coalesce window (4 ms) to batch rapid snapshot frames.
                Timer::after_millis(4).await;
            }
        }
    }
}
