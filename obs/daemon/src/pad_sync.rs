use greycode_obs_protocol::{FrameFlags, HostFrame, HostToPad, KEY_COUNT};

use crate::domain::PadView;

/// Computes minimal wire deltas from [`PadView`] or emits a full atomic
/// `SNAPSHOT_BEGIN .. SNAPSHOT_END` burst on connect or firmware reboot.
#[derive(Debug, Default)]
pub struct PadStateDiffer {
    last_view: Option<PadView>,
    seq: u8,
    snapshot_epoch: u8,
}

impl PadStateDiffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear cached pad state so the next sync emits a complete atomic snapshot.
    pub fn reset(&mut self) {
        self.last_view = None;
    }

    pub fn next_seq(&mut self) -> u8 {
        let s = self.seq;
        self.seq = self.seq.wrapping_add(1);
        s
    }

    pub fn snapshot_epoch(&self) -> u8 {
        self.snapshot_epoch
    }

    /// Wrap a standalone one-off message (`HostHello`, `Heartbeat`, `SetToast`, `EnterBootloader`).
    pub fn make_frame(&mut self, flags: FrameFlags, msg: HostToPad) -> HostFrame {
        let seq = self.next_seq();
        HostFrame::new(seq, flags, msg)
    }

    /// Build a complete idempotent `SNAPSHOT_BEGIN .. SNAPSHOT_END` burst and
    /// cache `view` as the new baseline.
    pub fn build_snapshot(&mut self, view: &PadView) -> Vec<HostFrame> {
        self.snapshot_epoch = self.snapshot_epoch.wrapping_add(1);

        let mut msgs: Vec<HostToPad> = Vec::with_capacity(18 + view.menu_items.len());
        msgs.push(HostToPad::SetDeviceConfig(view.device_config));
        msgs.push(HostToPad::SetTopBar(view.top_bar));
        for slot in &view.scene_slots {
            msgs.push(HostToPad::SetSceneSlot(*slot));
        }
        msgs.push(HostToPad::SetAudioState(view.audio));
        msgs.push(HostToPad::SetMenuHeader(view.menu_header));
        if view.menu_header.active {
            for item in &view.menu_items {
                msgs.push(HostToPad::SetMenuItem(*item));
            }
        }
        msgs.push(HostToPad::SetConfirmOverlay(view.confirm_overlay));
        msgs.push(HostToPad::SetKeyLeds(view.key_leds));
        msgs.push(HostToPad::SetEdgeLeds(view.edge_leds));

        let total = msgs.len();
        let mut frames = Vec::with_capacity(total);
        for (i, msg) in msgs.into_iter().enumerate() {
            let mut flags = FrameFlags::EMPTY;
            if i == 0 {
                flags |= FrameFlags::SNAPSHOT_BEGIN;
            }
            if i + 1 == total {
                flags |= FrameFlags::SNAPSHOT_END;
            }
            let seq = self.next_seq();
            frames.push(HostFrame::new(seq, flags, msg));
        }

        self.last_view = Some(view.clone());
        frames
    }

    /// Emit minimal frames representing only the fields that changed since the
    /// previous sync. Emits a full snapshot if no baseline exists yet.
    pub fn diff(&mut self, view: &PadView) -> Vec<HostFrame> {
        let Some(prev) = self.last_view.clone() else {
            return self.build_snapshot(view);
        };

        let mut frames = Vec::new();

        if view.device_config != prev.device_config {
            frames.push(self.make_frame(
                FrameFlags::EMPTY,
                HostToPad::SetDeviceConfig(view.device_config),
            ));
        }
        if view.top_bar != prev.top_bar {
            frames.push(self.make_frame(FrameFlags::EMPTY, HostToPad::SetTopBar(view.top_bar)));
        }
        for i in 0..KEY_COUNT {
            if view.scene_slots[i] != prev.scene_slots[i] {
                frames.push(self.make_frame(
                    FrameFlags::EMPTY,
                    HostToPad::SetSceneSlot(view.scene_slots[i]),
                ));
            }
        }
        if view.audio != prev.audio {
            frames.push(self.make_frame(FrameFlags::EMPTY, HostToPad::SetAudioState(view.audio)));
        }

        // Menu items and header
        if view.menu_header.active {
            let prev_was_active = prev.menu_header.active;
            for (idx, item) in view.menu_items.iter().enumerate() {
                let changed = !prev_was_active || prev.menu_items.get(idx) != Some(item);
                if changed {
                    frames.push(self.make_frame(FrameFlags::EMPTY, HostToPad::SetMenuItem(*item)));
                }
            }
        }
        if view.menu_header != prev.menu_header {
            frames.push(self.make_frame(
                FrameFlags::EMPTY,
                HostToPad::SetMenuHeader(view.menu_header),
            ));
        }

        if view.confirm_overlay != prev.confirm_overlay {
            frames.push(self.make_frame(
                FrameFlags::EMPTY,
                HostToPad::SetConfirmOverlay(view.confirm_overlay),
            ));
        }
        if view.key_leds != prev.key_leds {
            frames.push(self.make_frame(FrameFlags::EMPTY, HostToPad::SetKeyLeds(view.key_leds)));
        }
        if view.edge_leds != prev.edge_leds {
            frames.push(self.make_frame(FrameFlags::EMPTY, HostToPad::SetEdgeLeds(view.edge_leds)));
        }

        self.last_view = Some(view.clone());
        frames
    }
}
