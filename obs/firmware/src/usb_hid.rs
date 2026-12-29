//! Single Vendor Raw HID USB device (`1209:0002`, `0xFF60`/`0x61`, 64-byte IN & OUT, 1 ms poll).
//!
//! Zero keyboard, mouse, consumer, or CDC interfaces are exposed so the pad can never
//! inject accidental OS keystrokes during live broadcasts.

use embassy_rp::flash::{Blocking, Flash};
use embassy_rp::peripherals::{FLASH, USB};
use embassy_rp::usb::Driver;
use embassy_rp::Peri;
use embassy_usb::class::hid::{
    Config as HidConfig, HidBootProtocol, HidReader, HidReaderWriter, HidSubclass, HidWriter,
    State as HidState,
};
use embassy_usb::{Builder, Config as UsbConfig, Handler, UsbDevice};
use greycode_obs_protocol::{
    decode_host_frame, encode_pad_frame, peek_header, Ack, AckStatus, CodecError, FrameFlags,
    PadToHost, SettingId, REPORT_SIZE,
};
use portable_atomic::Ordering;
use static_cell::StaticCell;

use crate::board::{FLASH_SIZE, USB_MANUFACTURER, USB_PID, USB_PRODUCT, USB_VID};
use crate::state::{
    enqueue_pad_msg, enqueue_setting_changed, mark_oled_dirty, now_ms, request_bootloader,
    APP_STATE, TX_CHANNEL, USB_CONFIGURED, USB_SUSPENDED,
};

/// 34-byte Vendor Raw HID report descriptor:
/// Usage Page `0xFF60`, Usage `0x61`, 64-byte Input (`0x62`) & 64-byte Output (`0x63`),
/// NO Report IDs on the wire.
pub const RAW_HID_REPORT_DESC: &[u8] = &[
    0x06, 0x60, 0xFF, // Usage Page (Vendor Defined 0xFF60)
    0x09, 0x61, // Usage (0x61)
    0xA1, 0x01, // Collection (Application)
    0x09, 0x62, //   Usage (0x62 - Input)
    0x15, 0x00, //   Logical Minimum (0)
    0x26, 0xFF, 0x00, //   Logical Maximum (255)
    0x75, 0x08, //   Report Size (8 bits)
    0x95, 0x40, //   Report Count (64 bytes)
    0x81, 0x02, //   Input (Data, Var, Abs)
    0x09, 0x63, //   Usage (0x63 - Output)
    0x15, 0x00, //   Logical Minimum (0)
    0x26, 0xFF, 0x00, //   Logical Maximum (255)
    0x75, 0x08, //   Report Size (8 bits)
    0x95, 0x40, //   Report Count (64 bytes)
    0x91, 0x02, //   Output (Data, Var, Abs)
    0xC0, // End Collection
];

static CONFIG_DESC: StaticCell<[u8; 128]> = StaticCell::new();
static BOS_DESC: StaticCell<[u8; 128]> = StaticCell::new();
static MSOS_DESC: StaticCell<[u8; 128]> = StaticCell::new();
static CONTROL_BUF: StaticCell<[u8; 128]> = StaticCell::new();
static HID_STATE: StaticCell<HidState<'static>> = StaticCell::new();
static DEVICE_HANDLER: StaticCell<ObsDeviceHandler> = StaticCell::new();
static SERIAL_BUF: StaticCell<[u8; 16]> = StaticCell::new();

/// Read the 64-bit unique ID from `W25Q128JVSIQ` flash as a 16-hex ASCII string
/// (or deterministic fallback `"0000000000000000"` if unavailable), and derive a
/// non-zero `boot_nonce`.
pub fn read_flash_serial_and_nonce(flash_peri: Peri<'static, FLASH>) -> (&'static str, u16) {
    let mut uid = [0u8; 8];
    let mut flash = Flash::<FLASH, Blocking, FLASH_SIZE>::new_blocking(flash_peri);
    if flash.blocking_unique_id(&mut uid).is_err() {
        uid = [0u8; 8];
    }

    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut ascii = [b'0'; 16];
    for (i, byte) in uid.iter().enumerate() {
        ascii[i * 2] = HEX[usize::from(byte >> 4)];
        ascii[i * 2 + 1] = HEX[usize::from(byte & 0x0F)];
    }

    let stored = SERIAL_BUF.init(ascii);
    // Safety: `HEX` contains exclusively ASCII bytes (`0-9`, `A-F`), which is valid UTF-8.
    let serial = core::str::from_utf8(stored).unwrap_or("0000000000000000");

    let mut nonce = u16::from_le_bytes([
        uid[0] ^ uid[2] ^ uid[4] ^ uid[6],
        uid[1] ^ uid[3] ^ uid[5] ^ uid[7],
    ]);
    nonce ^= (now_ms() as u16).rotate_left(3);
    if nonce == 0 {
        nonce = 0x5A3C;
    }

    (serial, nonce)
}

struct ObsDeviceHandler;

impl Handler for ObsDeviceHandler {
    fn configured(&mut self, configured: bool) {
        USB_CONFIGURED.store(configured, Ordering::Release);
        if !configured {
            APP_STATE.lock(|cell| {
                let mut s = cell.borrow_mut();
                s.host_connected = false;
                s.confirm.active = false;
                s.menu_header.active = false;
            });
            mark_oled_dirty();
        }
    }

    fn suspended(&mut self, suspended: bool) {
        USB_SUSPENDED.store(suspended, Ordering::Release);
        if !suspended {
            let now = now_ms();
            APP_STATE.lock(|cell| {
                cell.borrow_mut().record_activity(now);
            });
        }
        mark_oled_dirty();
    }
}

pub type ObsUsbDevice = UsbDevice<'static, Driver<'static, USB>>;
pub type ObsHidReader = HidReader<'static, Driver<'static, USB>, REPORT_SIZE>;
pub type ObsHidWriter = HidWriter<'static, Driver<'static, USB>, REPORT_SIZE>;

/// Construct the single-interface Vendor Raw HID USB device and split reader/writer endpoints.
pub fn build_usb_hid(
    driver: Driver<'static, USB>,
    serial_number: &'static str,
) -> (ObsUsbDevice, ObsHidReader, ObsHidWriter) {
    let mut cfg = UsbConfig::new(USB_VID, USB_PID);
    cfg.manufacturer = Some(USB_MANUFACTURER);
    cfg.product = Some(USB_PRODUCT);
    cfg.serial_number = Some(serial_number);
    cfg.max_power = 500;
    cfg.max_packet_size_0 = 64;
    cfg.composite_with_iads = false;
    cfg.device_class = 0x00;
    cfg.device_sub_class = 0x00;
    cfg.device_protocol = 0x00;

    let mut builder = Builder::new(
        driver,
        cfg,
        CONFIG_DESC.init([0u8; 128]),
        BOS_DESC.init([0u8; 128]),
        MSOS_DESC.init([0u8; 128]),
        CONTROL_BUF.init([0u8; 128]),
    );

    builder.handler(DEVICE_HANDLER.init(ObsDeviceHandler));

    let hid_cfg = HidConfig {
        report_descriptor: RAW_HID_REPORT_DESC,
        request_handler: None,
        poll_ms: 1,
        max_packet_size: REPORT_SIZE as u16,
        hid_subclass: HidSubclass::No,
        hid_boot_protocol: HidBootProtocol::None,
    };

    let hid_rw = HidReaderWriter::<_, REPORT_SIZE, REPORT_SIZE>::new(
        &mut builder,
        HID_STATE.init(HidState::new()),
        hid_cfg,
    );

    let (reader, writer) = hid_rw.split();
    let usb = builder.build();

    (usb, reader, writer)
}

/// Runs the core USB device state machine.
#[embassy_executor::task]
pub async fn usb_device_task(mut usb: ObsUsbDevice) -> ! {
    usb.run().await
}

/// Receives 64-byte Host -> Pad HID reports, decodes `HostToPad` frames, and updates `APP_STATE`.
#[embassy_executor::task]
pub async fn usb_rx_task(mut reader: ObsHidReader) -> ! {
    let mut buf = [0u8; REPORT_SIZE];

    loop {
        reader.ready().await;
        match reader.read(&mut buf).await {
            Ok(n) if n == REPORT_SIZE => {
                let now = now_ms();
                match decode_host_frame(&buf) {
                    Ok(frame) => {
                        let res =
                            APP_STATE.lock(|cell| cell.borrow_mut().apply_host_frame(&frame, now));

                        if let Some(hello) = res.send_pad_hello {
                            enqueue_pad_msg(PadToHost::PadHello(hello));
                        }
                        if let Some(b) = res.sync_brightness {
                            enqueue_setting_changed(SettingId::Brightness, b);
                        }
                        if let Some(ppd) = res.sync_detents {
                            enqueue_setting_changed(SettingId::PulsesPerDetent, ppd);
                        }
                        if let Some(ack) = res.send_ack {
                            enqueue_pad_msg(PadToHost::Ack(ack));
                        }
                        if res.signal_oled {
                            mark_oled_dirty();
                        }
                        if res.enter_bootloader {
                            request_bootloader();
                        }
                    }
                    Err(err) => {
                        // Reply with error Ack if header was valid and host requested ACK.
                        if let Ok(hdr) = peek_header(&buf) {
                            if hdr.flags.contains(FrameFlags::ACK_REQ) {
                                let status = match err {
                                    CodecError::UnknownMessageType(_) => AckStatus::Unknown,
                                    CodecError::UnsupportedVersion(_) => AckStatus::BadVersion,
                                    CodecError::InvalidBootloaderGuard => AckStatus::Rejected,
                                    _ => AckStatus::BadPayload,
                                };
                                enqueue_pad_msg(PadToHost::Ack(Ack {
                                    acked_seq: hdr.seq,
                                    acked_msg_type: hdr.msg_type,
                                    status,
                                }));
                            }
                        }
                    }
                }
            }
            Ok(_) => {
                // Short/malformed report; ignore cleanly.
            }
            Err(_) => {
                // Endpoint disabled/reset; outer loop re-awaits `reader.ready()`.
            }
        }
    }
}

/// Sends queued 64-byte Pad -> Host HID frames over the Interrupt IN endpoint.
#[embassy_executor::task]
pub async fn usb_tx_task(mut writer: ObsHidWriter) -> ! {
    loop {
        writer.ready().await;
        let frame = TX_CHANNEL.receive().await;
        let raw = encode_pad_frame(frame.seq, frame.flags, &frame.msg);
        let _ = writer.write(&raw).await;
    }
}
