//! The sound-card selector of the Audio page.

use crossterm::event::{KeyCode, KeyEvent};

use crate::alsa::devices;
use crate::shared::lock;
use crate::ui::App;

impl App {
    pub(super) fn audio_device(&self) -> String {
        let active = lock(&self.engine.active_device).clone();
        if active.is_empty() {
            self.device.clone()
        } else {
            active
        }
    }

    pub(super) fn open_device_selector(&mut self) {
        let cards = devices::enumerate_cards();
        self.devices = cards
            .into_iter()
            .flat_map(|card| card.devices)
            .filter(|device| device.playback && device.capture)
            .collect();
        self.sync_selected_device();
        if self.devices.is_empty() {
            self.status = "No duplex hw: PCM found.".to_string();
        }
        self.device_open = true;
    }

    pub(super) fn sync_selected_device(&mut self) {
        let active = self.audio_device();
        self.selected_device = active_device_index(&self.devices, &active).unwrap_or(0);
    }

    pub(super) fn handle_device_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.device_open = false,
            KeyCode::Char('q') => self.request_quit(),
            KeyCode::Up => {
                if !self.devices.is_empty() {
                    self.selected_device =
                        (self.selected_device + self.devices.len() - 1) % self.devices.len();
                }
            }
            KeyCode::Down => {
                if !self.devices.is_empty() {
                    self.selected_device = (self.selected_device + 1) % self.devices.len();
                }
            }
            KeyCode::Char('r') => self.open_device_selector(),
            KeyCode::Enter => {
                if let Some(device) = self.devices.get(self.selected_device) {
                    self.device = device.canonical_name();
                    self.audio_dirty = true;
                    self.status = format!("Target device: {} (press a to apply)", self.device);
                }
                self.device_open = false;
            }
            _ => {}
        }
    }
}

/// Finds the entry that names `active`, whichever spelling was saved.
pub(super) fn active_device_index(devices: &[devices::DeviceInfo], active: &str) -> Option<usize> {
    let active = crate::device_spec::canonical_device(active).ok()?;
    devices
        .iter()
        .position(|device| device.hw_name() == active || device.canonical_name() == active)
}
