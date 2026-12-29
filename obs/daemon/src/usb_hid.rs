use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use greycode_obs_protocol::{
    FrameFlags, Heartbeat, HostFrame, HostHello, HostHelloFlags, HostToPad, PadFrame, PadToHost,
    DEFAULT_HEARTBEAT_TIMEOUT_MS, HID_USAGE_PAGE, PROTOCOL_VERSION, REPORT_SIZE,
};
use hidapi::{HidApi, HidDevice};
use tokio::sync::mpsc;
use tracing::{debug, info, trace, warn};

/// Events emitted from the dedicated blocking USB HID OS thread to the Tokio controller loop.
#[derive(Debug)]
pub enum UsbEvent {
    Connected { serial: Option<String> },
    Disconnected,
    Frame(PadToHost),
}

/// Target hardware identity for USB Raw HID matching.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HidTarget {
    pub vid: u16,
    pub pid: u16,
    pub serial: Option<String>,
}

/// Handle to the running blocking USB HID I/O thread.
pub struct HidWorkerHandle {
    shutdown: Arc<AtomicBool>,
    snapshot_epoch: Arc<AtomicU8>,
    join: Option<JoinHandle<()>>,
}

impl HidWorkerHandle {
    /// Update the snapshot epoch advertised in 1 Hz `Heartbeat` packets.
    pub fn set_snapshot_epoch(&self, epoch: u8) {
        self.snapshot_epoch.store(epoch, Ordering::Relaxed);
    }

    /// Signal the HID thread to stop and wait for clean exit.
    pub fn stop(mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for HidWorkerHandle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

/// Spawn a dedicated blocking OS thread managing USB Raw HID discovery,
/// hot-plug reconnect, 65-byte write (`[0x00, frame[64]]`), 64-byte read,
/// and 1 Hz `Heartbeat`.
pub fn spawn_hid_worker(
    target: HidTarget,
    out_rx: std::sync::mpsc::Receiver<HostFrame>,
    in_tx: mpsc::Sender<UsbEvent>,
) -> std::io::Result<HidWorkerHandle> {
    let shutdown = Arc::new(AtomicBool::new(false));
    let snapshot_epoch = Arc::new(AtomicU8::new(0));

    let shutdown_clone = Arc::clone(&shutdown);
    let epoch_clone = Arc::clone(&snapshot_epoch);

    let join = thread::Builder::new()
        .name("hid-io".to_string())
        .spawn(move || {
            hid_thread_main(target, out_rx, in_tx, shutdown_clone, epoch_clone);
        })?;

    Ok(HidWorkerHandle {
        shutdown,
        snapshot_epoch,
        join: Some(join),
    })
}

fn hid_thread_main(
    target: HidTarget,
    out_rx: std::sync::mpsc::Receiver<HostFrame>,
    in_tx: mpsc::Sender<UsbEvent>,
    shutdown: Arc<AtomicBool>,
    snapshot_epoch: Arc<AtomicU8>,
) {
    let start_instant = Instant::now();
    let mut api = match HidApi::new() {
        Ok(api) => api,
        Err(err) => {
            warn!(?err, "failed to initialize hidapi; USB pad I/O unavailable");
            return;
        }
    };

    let mut hb_seq: u8 = 0x80;

    while !shutdown.load(Ordering::Relaxed) {
        // Drain stale outbound frames while disconnected
        while out_rx.try_recv().is_ok() {}

        let Some((device, serial)) = try_open_pad(&mut api, &target) else {
            sleep_interruptible(Duration::from_millis(500), &shutdown);
            continue;
        };

        info!(
            vid = format_args!("0x{:04X}", target.vid),
            pid = format_args!("0x{:04X}", target.pid),
            serial = serial.as_deref().unwrap_or("<none>"),
            "connected to greycode-obs USB Raw HID pad"
        );

        // Send initial HostHello requesting PadHello
        let hello = HostFrame::new(
            hb_seq,
            FrameFlags::EMPTY,
            HostToPad::HostHello(HostHello {
                proto_ver: PROTOCOL_VERSION,
                flags: HostHelloFlags::REQ_PAD_HELLO,
                heartbeat_timeout_ms: DEFAULT_HEARTBEAT_TIMEOUT_MS,
            }),
        );
        hb_seq = hb_seq.wrapping_add(1);
        if let Err(err) = write_host_frame(&device, &hello) {
            warn!(?err, "failed to write initial HostHello; reconnecting");
            sleep_interruptible(Duration::from_millis(500), &shutdown);
            continue;
        }

        if in_tx.blocking_send(UsbEvent::Connected { serial }).is_err() {
            break;
        }

        let mut last_heartbeat = Instant::now();
        let mut rx_buf = [0u8; REPORT_SIZE];

        while !shutdown.load(Ordering::Relaxed) {
            // 1. Drain outbound frames from controller
            let mut write_failed = false;
            while let Ok(frame) = out_rx.try_recv() {
                if let Err(err) = write_host_frame(&device, &frame) {
                    warn!(?err, "USB HID write error; disconnecting pad");
                    write_failed = true;
                    break;
                }
            }
            if write_failed {
                break;
            }

            // 2. 1 Hz Heartbeat
            if last_heartbeat.elapsed() >= Duration::from_secs(1) {
                last_heartbeat = Instant::now();
                let uptime_ms = start_instant
                    .elapsed()
                    .as_millis()
                    .min(u128::from(u32::MAX)) as u32;
                let hb = HostFrame::new(
                    hb_seq,
                    FrameFlags::EMPTY,
                    HostToPad::Heartbeat(Heartbeat {
                        host_uptime_ms: uptime_ms,
                        snapshot_epoch: snapshot_epoch.load(Ordering::Relaxed),
                    }),
                );
                hb_seq = hb_seq.wrapping_add(1);
                if let Err(err) = write_host_frame(&device, &hb) {
                    warn!(?err, "USB HID heartbeat write error; disconnecting pad");
                    break;
                }
            }

            // 3. Poll inbound 64-byte Raw HID report (10 ms timeout)
            match device.read_timeout(&mut rx_buf, 10) {
                Ok(0) => {}
                Ok(n) if n == REPORT_SIZE => match PadFrame::decode(&rx_buf) {
                    Ok(frame) => {
                        trace!(seq = frame.seq, msg = ?frame.msg, "received PadFrame");
                        if in_tx.blocking_send(UsbEvent::Frame(frame.msg)).is_err() {
                            return;
                        }
                    }
                    Err(err) => {
                        debug!(?err, "ignored malformed 64-byte HID frame");
                    }
                },
                Ok(n) => {
                    debug!(bytes = n, "ignored short HID report");
                }
                Err(err) => {
                    warn!(?err, "USB HID read error; pad disconnected");
                    break;
                }
            }
        }

        info!("greycode-obs USB Raw HID pad disconnected");
        if in_tx.blocking_send(UsbEvent::Disconnected).is_err() {
            break;
        }
        sleep_interruptible(Duration::from_millis(500), &shutdown);
    }
}

fn try_open_pad(api: &mut HidApi, target: &HidTarget) -> Option<(HidDevice, Option<String>)> {
    if let Err(err) = api.refresh_devices() {
        debug!(?err, "hidapi refresh_devices failed");
        return None;
    }

    for dev in api.device_list() {
        if dev.vendor_id() != target.vid || dev.product_id() != target.pid {
            continue;
        }
        // Require Vendor Raw HID usage page 0xFF60 (allow 0 when Linux hidraw omits usage_page).
        let up = dev.usage_page();
        if up != HID_USAGE_PAGE && up != 0 {
            continue;
        }
        let dev_serial = dev.serial_number().map(str::to_string);
        if let Some(ref want_serial) = target.serial {
            if dev_serial.as_deref() != Some(want_serial.as_str()) {
                continue;
            }
        }
        match api.open_path(dev.path()) {
            Ok(opened) => return Some((opened, dev_serial)),
            Err(err) => {
                debug!(?err, path = ?dev.path(), "failed to open matching HID device");
            }
        }
    }
    None
}

/// Write a 64-byte `HostFrame` using hidapi's 65-byte `[0x00, frame[64]]` convention
/// (report ID 0x00 prefix is stripped by the OS when the descriptor uses no Report IDs).
fn write_host_frame(device: &HidDevice, frame: &HostFrame) -> hidapi::HidResult<()> {
    let mut wire = [0u8; REPORT_SIZE + 1];
    wire[0] = 0x00;
    let encoded = frame.encode();
    wire[1..].copy_from_slice(&encoded);
    device.write(&wire)?;
    Ok(())
}

fn sleep_interruptible(total: Duration, shutdown: &AtomicBool) {
    let step = Duration::from_millis(50);
    let mut elapsed = Duration::ZERO;
    while elapsed < total && !shutdown.load(Ordering::Relaxed) {
        let chunk = step.min(total - elapsed);
        thread::sleep(chunk);
        elapsed += chunk;
    }
}
