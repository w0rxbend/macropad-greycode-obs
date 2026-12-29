//! PIO0 SM0 + DMA SK6812 RGB LED driver on GP16 with 60 Hz animations and 320 mA current clamp.
//!
//! Hardware chain (`GP16` via `74LVC1T45` 3.3V->5V):
//! - `0..=8`: 9x `SK6812MINI-E` (keys, row-major)
//! - `9..=14`: 6x `SK6812 SIDE-A` (front edge tally, left-to-right)
//!
//! PIO timing: 10 cycles/bit @ 8 MHz (`2 / 3 / 5` split):
//! - `T0H = 2 / 8 MHz = 0.250 us`, `T0L = 8 / 8 MHz = 1.000 us`
//! - `T1H = 5 / 8 MHz = 0.625 us`, `T1L = 5 / 8 MHz = 0.625 us`
//! - Reset latch gap = `120 us` (> 80 us SK6812 spec).

use embassy_rp::clocks::clk_sys_freq;
use embassy_rp::dma::{self, ChannelInstance};
use embassy_rp::interrupt;
use embassy_rp::pio::{
    Common, Config, FifoJoin, Instance, LoadedProgram, PioPin, ShiftConfig, ShiftDirection,
    StateMachine,
};
use embassy_rp::Peri;
use embassy_time::{Duration, Ticker, Timer};
use fixed::types::U24F8;
use greycode_obs_protocol::{
    clamp_brightness, EdgeLedMode, LedEffect, Rgb, EDGE_LED_COUNT, KEY_COUNT, TOTAL_LED_COUNT,
};
use portable_atomic::Ordering;

use crate::board::MAX_LED_CHANNEL_SUM;
use crate::state::{now_ms, APP_STATE, USB_SUSPENDED};

const T1: u8 = 2; // 0.250 us high start pulse
const T2: u8 = 3; // 0.375 us data pulse (T1H = 0.625 us)
const T3: u8 = 5; // 0.625 us low tail (T0L = 1.000 us, T1L = 0.625 us)
const CYCLES_PER_BIT: u32 = (T1 + T2 + T3) as u32; // 10 cycles @ 8 MHz = 800 kHz

/// 64-entry quarter/full sine table (`0..=255`) for allocation-free smooth LED breathing.
#[rustfmt::skip]
const SINE_64: [u8; 64] = [
    128, 140, 152, 165, 176, 188, 198, 208,
    218, 226, 234, 240, 245, 250, 253, 254,
    255, 254, 253, 250, 245, 240, 234, 226,
    218, 208, 198, 188, 176, 165, 152, 140,
    128, 115, 103,  90,  79,  67,  57,  47,
     37,  29,  21,  15,  10,   5,   2,   1,
      0,   1,   2,   5,  10,  15,  21,  29,
     37,  47,  57,  67,  79,  90, 103, 115,
];

/// Inline PIO SK6812 driver targeting exact `2 / 3 / 5` timing and GRB wire order.
pub struct Sk6812Driver<'d, P: Instance, const SM: usize> {
    dma: dma::Channel<'d>,
    sm: StateMachine<'d, P, SM>,
}

impl<'d, P: Instance, const SM: usize> Sk6812Driver<'d, P, SM> {
    pub fn load_program(common: &mut Common<'d, P>) -> LoadedProgram<'d, P> {
        let side_set = pio::SideSet::new(false, 1, false);
        let mut a: pio::Assembler<32> = pio::Assembler::new_with_side_set(side_set);

        let mut wrap_target = a.label();
        let mut wrap_source = a.label();
        let mut do_zero = a.label();

        a.set_with_side_set(pio::SetDestination::PINDIRS, 1, 0);
        a.bind(&mut wrap_target);
        // Low tail (T3 = 5 cycles) while shifting next MSB into X.
        a.out_with_delay_and_side_set(pio::OutDestination::X, 1, T3 - 1, 0);
        // High start pulse (T1 = 2 cycles) and branch if bit == 0.
        a.jmp_with_delay_and_side_set(pio::JmpCondition::XIsZero, &mut do_zero, T1 - 1, 1);
        // Bit == 1: stay high for T2 = 3 cycles, then wrap to low tail.
        a.jmp_with_delay_and_side_set(pio::JmpCondition::Always, &mut wrap_target, T2 - 1, 1);
        a.bind(&mut do_zero);
        // Bit == 0: drop low for T2 = 3 cycles, then wrap to low tail.
        a.nop_with_delay_and_side_set(T2 - 1, 0);
        a.bind(&mut wrap_source);

        let prg = a.assemble_with_wrap(wrap_source, wrap_target);
        common.load_program(&prg)
    }

    pub fn new<D: ChannelInstance>(
        common: &mut Common<'d, P>,
        mut sm: StateMachine<'d, P, SM>,
        dma: Peri<'d, D>,
        irq: impl interrupt::typelevel::Binding<D::Interrupt, dma::InterruptHandler<D>> + 'd,
        pin: Peri<'d, impl PioPin>,
        program: &LoadedProgram<'d, P>,
    ) -> Self {
        let mut cfg = Config::default();

        let out_pin = common.make_pio_pin(pin);
        cfg.set_out_pins(&[&out_pin]);
        cfg.set_set_pins(&[&out_pin]);
        cfg.use_program(program, &[&out_pin]);

        // 800 kHz * 10 cycles/bit = 8 MHz state-machine clock.
        let clock_khz = U24F8::from_num(clk_sys_freq() / 1_000);
        let bit_clock_khz = U24F8::from_num(800 * CYCLES_PER_BIT);
        cfg.clock_divider = clock_khz / bit_clock_khz;

        cfg.fifo_join = FifoJoin::TxOnly;
        cfg.shift_out = ShiftConfig {
            auto_fill: true,
            threshold: 24,
            direction: ShiftDirection::Left,
        };

        sm.set_config(&cfg);
        sm.set_enable(true);

        Self {
            dma: dma::Channel::new(dma, irq),
            sm,
        }
    }

    /// Transmit 15 GRB frames via DMA followed by a 120 us SK6812 latch reset gap.
    pub async fn write(&mut self, leds: &[Rgb; TOTAL_LED_COUNT]) {
        let mut words = [0u32; TOTAL_LED_COUNT];
        for (dst, rgb) in words.iter_mut().zip(leds.iter()) {
            *dst = pack_grb(*rgb);
        }

        self.sm.tx().dma_push(&mut self.dma, &words, false).await;
        Timer::after_micros(120).await;
    }
}

/// Pack `Rgb` into 24-bit left-aligned GRB word for PIO MSB-first shift-out.
#[inline]
const fn pack_grb(c: Rgb) -> u32 {
    ((c.g as u32) << 24) | ((c.r as u32) << 16) | ((c.b as u32) << 8)
}

#[inline]
fn sine_wave(now_ms: u64, period_ms: u16, min_scale: u8, max_scale: u8) -> u8 {
    let period = u64::from(period_ms.max(100));
    let phase = ((now_ms % period) * 64 / period) as usize;
    let s = u16::from(SINE_64[phase & 63]);
    let span = u16::from(max_scale.saturating_sub(min_scale));
    min_scale.saturating_add(((s * span) / 255) as u8)
}

#[inline]
fn scale_rgb(c: Rgb, factor: u8) -> Rgb {
    let f = u16::from(factor);
    Rgb::new(
        ((u16::from(c.r) * f) / 255) as u8,
        ((u16::from(c.g) * f) / 255) as u8,
        ((u16::from(c.b) * f) / 255) as u8,
    )
}

/// Apply dual safety power cap:
/// 1. Global brightness hard-clamped `<= MAX_BRIGHTNESS_CAP (160)`.
/// 2. Per-frame dynamic `320 mA` current clamp (`MAX_LED_CHANNEL_SUM = 5185`), preserving hue.
fn apply_power_caps(leds: &mut [Rgb; TOTAL_LED_COUNT], raw_brightness: u8) {
    let eff_brightness = clamp_brightness(raw_brightness);
    let mut sum: u32 = 0;

    for led in leds.iter_mut() {
        *led = scale_rgb(*led, eff_brightness);
        sum += u32::from(led.r) + u32::from(led.g) + u32::from(led.b);
    }

    if sum > MAX_LED_CHANNEL_SUM {
        let scale_256 = (MAX_LED_CHANNEL_SUM * 256) / sum;
        for led in leds.iter_mut() {
            led.r = ((u32::from(led.r) * scale_256) >> 8) as u8;
            led.g = ((u32::from(led.g) * scale_256) >> 8) as u8;
            led.b = ((u32::from(led.b) * scale_256) >> 8) as u8;
        }
    }
}

/// Render one 60 Hz LED frame from shared `AppState`.
fn render_frame(now_ms: u64) -> [Rgb; TOTAL_LED_COUNT] {
    if USB_SUSPENDED.load(Ordering::Acquire) {
        return [Rgb::BLACK; TOTAL_LED_COUNT];
    }

    let (entering_boot, link_alive, brightness, offline_menu_open, key_leds, edge_leds) = APP_STATE
        .lock(|cell| {
            let s = cell.borrow();
            (
                s.entering_bootloader,
                s.is_link_alive(now_ms),
                s.brightness,
                s.offline_menu.active,
                s.key_leds,
                s.edge_leds,
            )
        });

    if entering_boot {
        return [Rgb::BLACK; TOTAL_LED_COUNT];
    }

    let mut frame = [Rgb::BLACK; TOTAL_LED_COUNT];

    if !link_alive {
        // Standalone offline / no-daemon visual:
        // Keys off (Key 8 dim white hint when offline maintenance menu is open),
        // front edge slow blue pulse (#1848FF, 3200 ms sine).
        if offline_menu_open {
            frame[7] = Rgb::new(0x50, 0x50, 0x50);
        }
        let pulse = sine_wave(now_ms, 3_200, 32, 255);
        let blue = scale_rgb(Rgb::new(0x18, 0x48, 0xFF), pulse);
        for slot in &mut frame[KEY_COUNT..TOTAL_LED_COUNT] {
            *slot = blue;
        }
        apply_power_caps(&mut frame, brightness);
        return frame;
    }

    // Per-key LEDs (0..=8)
    for (i, dst) in frame[..KEY_COUNT].iter_mut().enumerate() {
        let base = key_leds.rgb[i];
        *dst = match key_leds.effect[i] {
            LedEffect::Solid => base,
            LedEffect::PulseSlow => scale_rgb(base, sine_wave(now_ms, 2_400, 72, 255)),
            LedEffect::PulseFast => scale_rgb(base, sine_wave(now_ms, 700, 48, 255)),
            LedEffect::Blink => {
                if (now_ms / 200).is_multiple_of(2) {
                    base
                } else {
                    Rgb::BLACK
                }
            }
        };
    }

    // Front-edge LEDs (9..=14)
    let edge_slice = &mut frame[KEY_COUNT..KEY_COUNT + EDGE_LED_COUNT];
    let period = if edge_leds.period_ms == 0 {
        2_400
    } else {
        edge_leds.period_ms
    };

    match edge_leds.mode {
        EdgeLedMode::Solid => {
            edge_slice.fill(edge_leds.primary);
        }
        EdgeLedMode::Breathe => {
            let color = scale_rgb(edge_leds.primary, sine_wave(now_ms, period, 64, 255));
            edge_slice.fill(color);
        }
        EdgeLedMode::Split => {
            edge_slice[0..3].fill(edge_leds.primary);
            edge_slice[3..6].fill(edge_leds.secondary);
        }
        EdgeLedMode::SplitBreathe => {
            let f = sine_wave(now_ms, period, 64, 255);
            edge_slice[0..3].fill(scale_rgb(edge_leds.primary, f));
            edge_slice[3..6].fill(scale_rgb(edge_leds.secondary, f));
        }
        EdgeLedMode::FlashAlert => {
            let half = u64::from(period.max(100) / 2);
            let color = if (now_ms / half).is_multiple_of(2) {
                edge_leds.primary
            } else {
                Rgb::BLACK
            };
            edge_slice.fill(color);
        }
        EdgeLedMode::SlowPulse => {
            let slow_period = if edge_leds.period_ms == 0 {
                3_200
            } else {
                edge_leds.period_ms
            };
            let color = scale_rgb(edge_leds.primary, sine_wave(now_ms, slow_period, 32, 255));
            edge_slice.fill(color);
        }
        EdgeLedMode::Custom => {
            edge_slice.copy_from_slice(&edge_leds.per_led);
        }
    }

    apply_power_caps(&mut frame, brightness);
    frame
}

/// 60 Hz LED animation task driving `GP16` via `PIO0 SM0` + `DMA_CH0`.
#[embassy_executor::task]
pub async fn led_task(mut driver: Sk6812Driver<'static, embassy_rp::peripherals::PIO0, 0>) -> ! {
    // Ensure clean black state immediately at startup.
    driver.write(&[Rgb::BLACK; TOTAL_LED_COUNT]).await;

    let mut ticker = Ticker::every(Duration::from_micros(16_667));
    loop {
        let frame = render_frame(now_ms());
        driver.write(&frame).await;
        ticker.next().await;
    }
}
