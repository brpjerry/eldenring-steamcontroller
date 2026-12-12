//! The game's pad input layer (`FD4PadManager` / `CSPad`): walking a key's bindings to the
//! virtual inputs behind them, pressing, releasing and raw-polling those, and keeping mouse
//! input away from the game while the settings panel is open.

use eldenring::DLMap;
use eldenring::cs::{CSMenuManImp, CSMouseMan, CSPad, UserInputKey};
use eldenring::fd4::{FD4PadManager, InputType, InputTypeGroup};
use fromsoftware_shared::FromStatic;

use crate::state::{MOUSE_BUTTON_CODE_BASE, mouse_button_index};

/// Shared raw `CSPad` key codes for one D-pad direction across both `CSInGamePad` (gameplay
/// weapon switches and pouch) and `CSMenuViewerPad` (HUD spell/item cycling and menu navigation),
/// resolved dynamically through each pad's own `input_type_group` / `CSKeyAssign`.
#[derive(Debug, Clone, Copy)]
pub struct DPadRawKeys {
    pub held: i32,
    pub tap: i32,
    pub long_hold: Option<i32>,
    pub menu_edge: i32,
    pub menu_repeat: i32,
}

pub const DPAD_UP_KEYS: DPadRawKeys = DPadRawKeys {
    held: 252,
    tap: 253,
    long_hold: Some(255),
    menu_edge: 305,
    menu_repeat: 306,
};
pub const DPAD_DOWN_KEYS: DPadRawKeys = DPadRawKeys {
    held: 256,
    tap: 257,
    long_hold: Some(259),
    menu_edge: 309,
    menu_repeat: 310,
};
pub const DPAD_RIGHT_KEYS: DPadRawKeys = DPadRawKeys {
    held: 260,
    tap: 261,
    long_hold: None,
    menu_edge: 313,
    menu_repeat: 314,
};
pub const DPAD_LEFT_KEYS: DPadRawKeys = DPadRawKeys {
    held: 264,
    tap: 265,
    long_hold: None,
    menu_edge: 317,
    menu_repeat: 318,
};

/// The bindings of `raw_key` the game would poll right now, as `(virtual input index, type)`: the
/// enabled ones (`state_1 && !state_2`) that have a non-negative virtual input index.
fn active_raw_bindings(pad: &CSPad, raw_key: i32) -> impl Iterator<Item = (i32, InputType)> {
    let check_map = unsafe { pad.input_code_check.as_ref() };
    let key_assign = unsafe { pad.key_assign.as_ref() };
    // SAFETY: `UserInputKey` is `#[repr(i32)]` and `DLMap` is keyed by that raw `i32` code.
    let raw_group_map =
        unsafe { &*(pad.input_type_group.as_ptr() as *const DLMap<i32, InputTypeGroup>) };
    raw_group_map
        .find(&raw_key)
        .into_iter()
        .flat_map(|group| group.iter())
        .filter_map(move |(mapped_input, input_type)| {
            let check = check_map.find(&mapped_input)?;
            if !check.state_1 || check.state_2 {
                return None;
            }
            let vidx = key_assign.get_virtual_input_index(mapped_input)?;
            (vidx >= 0).then_some((vidx, input_type))
        })
}

/// The bindings of `key` the game would poll right now, as `(virtual input index, type)`.
fn active_bindings(pad: &CSPad, key: UserInputKey) -> impl Iterator<Item = (i32, InputType)> {
    active_raw_bindings(pad, key as i32)
}

/// How many digital inputs the pad's virtual multi device holds.
fn digital_bit_capacity(pad: &CSPad) -> usize {
    let multi_device = unsafe { pad.pad_device.as_ref().virtual_multi_device.as_ref() };
    multi_device.virtual_input_data.dynamic_bitset.integer_count * 32
}

/// The mouse button state bound to the virtual input `vidx`, if any.
fn mouse_button_of(pad: &CSPad, vidx: i32) -> Option<usize> {
    let key_assign = unsafe { pad.key_assign.as_ref() };
    key_assign
        .mouse_button_states_map
        .find(&vidx)
        .copied()
        .and_then(mouse_button_index)
}

/// The virtual digital input to press for `raw_key`: its first active key-down binding,
/// preferring one that is not bound to the mouse.
pub fn resolve_raw_digital_vidx(pad: &CSPad, raw_key: i32) -> Option<i32> {
    let key_assign = unsafe { pad.key_assign.as_ref() };
    let bit_cap = digital_bit_capacity(pad);
    let mut mouse_bound = None;
    for (vidx, input_type) in active_raw_bindings(pad, raw_key) {
        if input_type != InputType::AreKeysDown || vidx as usize >= bit_cap {
            continue;
        }
        // Any mouse code counts here, not only the button states `mouse_button_index` accepts.
        let on_mouse = key_assign
            .mouse_button_states_map
            .find(&vidx)
            .is_some_and(|&code| code > MOUSE_BUTTON_CODE_BASE);
        if !on_mouse {
            return Some(vidx);
        }
        mouse_bound = mouse_bound.or(Some(vidx));
    }
    mouse_bound
}

/// The virtual digital input to press for `key`: its first active key-down binding, preferring
/// one that is not bound to the mouse.
pub fn resolve_digital_vidx(pad: &CSPad, key: UserInputKey) -> Option<i32> {
    resolve_raw_digital_vidx(pad, key as i32)
}

/// Reads the live physical digital state of `key` directly from `virtual_multi_device`,
/// ignoring `pad.allow_polling` so held buttons remain observable while menus are open.
pub fn poll_raw_digital_key(pad: &CSPad, key: UserInputKey) -> bool {
    let pad_device = unsafe { pad.pad_device.as_ref() };
    let multi_device = unsafe { pad_device.virtual_multi_device.as_ref() };
    let bit_cap = digital_bit_capacity(pad);
    active_bindings(pad, key).any(|(vidx, input_type)| {
        let index = vidx as usize;
        if index >= bit_cap {
            return false;
        }
        match input_type {
            InputType::AreKeysDown => {
                multi_device.get_virtual_digital_state(index)
                    || mouse_button_of(pad, vidx)
                        .is_some_and(|m| pad_device.unk78.mouse_button_states[m])
            }
            InputType::AreKeysUp => !multi_device.get_virtual_digital_state(index),
            InputType::IsStickMoving => multi_device.get_virtual_analog_state(index) != 0.0,
        }
    })
}

/// Presses `raw_key` on `pad` for this frame. False when the key has no usable binding.
pub fn inject_raw_digital_key(pad: &mut CSPad, raw_key: i32) -> bool {
    let Some(vidx) = resolve_raw_digital_vidx(pad, raw_key) else {
        return false;
    };
    let multi_device = unsafe { pad.pad_device.as_mut().virtual_multi_device.as_mut() };
    multi_device.set_virtual_digital_state(vidx as usize, true);
    true
}

/// Presses `key` on `pad` for this frame. False when the key has no usable binding.
pub fn inject_digital_key(pad: &mut CSPad, key: UserInputKey) -> bool {
    inject_raw_digital_key(pad, key as i32)
}

/// Writes a non-negative analog deflection (`0.0..=1.0`) to `key`'s active stick binding on `pad`
/// for this frame, applying the sign Elden Ring's `DLVirtualInputData` expects for that half-axis
/// (positive `0.0..=1.0` for forward/right/up, negative `-1.0..=0.0` for backward/left/down; each
/// direction resolves to its own virtual analog slot) and keeping whichever of the physical stick
/// value and `value` reaches further in that direction.
/// Returns false when `value` is not positive or `key` has no usable stick binding.
pub fn inject_analog_key(pad: &mut CSPad, key: UserInputKey, value: f32) -> bool {
    if !value.is_finite() || value <= 0.0 {
        return false;
    }
    let analog_cap = {
        let multi_device = unsafe { pad.pad_device.as_ref().virtual_multi_device.as_ref() };
        multi_device.virtual_input_data.analog_key_info.vector.len()
    };
    let Some(vidx) = active_bindings(pad, key)
        .find(|&(vidx, ty)| ty == InputType::IsStickMoving && (vidx as usize) < analog_cap)
        .map(|(vidx, _)| vidx as usize)
    else {
        return false;
    };
    let signed = value.clamp(0.0, 1.0) * analog_key_sign(key);
    let multi_device = unsafe { pad.pad_device.as_mut().virtual_multi_device.as_mut() };
    let current = multi_device.get_virtual_analog_state(vidx);
    let merged = if signed > 0.0 {
        current.max(signed)
    } else {
        current.min(signed)
    };
    multi_device.set_virtual_analog_state(vidx, merged);
    true
}

/// Sign expected in `DLVirtualInputData::analog_key_info` for each dedicated half-axis key.
fn analog_key_sign(key: UserInputKey) -> f32 {
    match key {
        UserInputKey::MoveBackwards
        | UserInputKey::MoveLeft
        | UserInputKey::MoveCameraDown
        | UserInputKey::MoveCameraLeft => -1.0,
        _ => 1.0,
    }
}

/// Releases every active key-down and stick binding of `key` on `pad`, including the mouse
/// button state behind a key-down binding.
pub fn clear_digital_key(pad: &mut CSPad, key: UserInputKey) {
    // Collected first: the walk borrows the pad the writes below mutate. A key has at most
    // four bindings.
    let mut targets = [None; 4];
    let bindings = active_bindings(pad, key).filter(|&(_, ty)| ty != InputType::AreKeysUp);
    for (target, (vidx, input_type)) in targets.iter_mut().zip(bindings) {
        let mouse_button = (input_type == InputType::AreKeysDown)
            .then(|| mouse_button_of(pad, vidx))
            .flatten();
        *target = Some((vidx as usize, input_type, mouse_button));
    }

    let bit_cap = digital_bit_capacity(pad);
    let pad_device = unsafe { pad.pad_device.as_mut() };
    let multi_device = unsafe { pad_device.virtual_multi_device.as_mut() };
    for (vidx, input_type, mouse_button) in targets.into_iter().flatten() {
        match input_type {
            InputType::AreKeysDown => {
                if vidx < bit_cap {
                    multi_device.set_virtual_digital_state(vidx, false);
                }
                if let Some(m) = mouse_button {
                    pad_device.unk78.mouse_button_states[m] = false;
                }
            }
            InputType::IsStickMoving => {
                multi_device.set_virtual_analog_state(vidx, 0.0);
            }
            InputType::AreKeysUp => {}
        }
    }
}

/// The game's cursor settings as they were before the settings panel opened.
#[derive(Default)]
pub struct SettingsCursor {
    saved_show_cursor: Option<bool>,
    saved_disable_mouse_cursor: Option<bool>,
}

impl SettingsCursor {
    /// Reveals Elden Ring's cursor and suppresses DirectInput / pad mouse inputs while the
    /// interactive settings panel is open, then restores prior cursor state on close.
    pub fn sync(&mut self, settings_open: bool) {
        if settings_open {
            if self.saved_show_cursor.is_none() {
                self.saved_show_cursor = unsafe { CSMouseMan::instance() }
                    .ok()
                    .map(|m| m.show_cursor);
            }
            if self.saved_disable_mouse_cursor.is_none() {
                self.saved_disable_mouse_cursor = unsafe { CSMenuManImp::instance() }
                    .ok()
                    .map(|m| m.disable_mouse_cursor);
            }
            if let Ok(mouse_man) = unsafe { CSMouseMan::instance_mut() } {
                mouse_man.show_cursor = true;
            }
            if let Ok(menu_man) = unsafe { CSMenuManImp::instance_mut() } {
                menu_man.disable_mouse_cursor = false;
            }
            if let Ok(pad_man) = unsafe { FD4PadManager::instance_mut() } {
                block_game_mouse_inputs(pad_man);
            }
        } else {
            if let Some(prev) = self.saved_show_cursor.take()
                && let Ok(mouse_man) = unsafe { CSMouseMan::instance_mut() }
            {
                mouse_man.show_cursor = prev;
            }
            if let Some(prev) = self.saved_disable_mouse_cursor.take()
                && let Ok(menu_man) = unsafe { CSMenuManImp::instance_mut() }
            {
                menu_man.disable_mouse_cursor = prev;
            }
        }
    }
}

fn block_game_mouse_inputs(pad_man: &mut FD4PadManager) {
    for pad_device_ptr in pad_man.pad_device_list.iter_mut() {
        let pad_device = unsafe { pad_device_ptr.as_mut() };
        pad_device.unk78.mouse_button_states.fill(false);

        let mouse_device = unsafe { pad_device.mouse_device.as_mut() };
        mouse_device.di_mouse_state.lx = 0;
        mouse_device.di_mouse_state.ly = 0;
        mouse_device.di_mouse_state.lz = 0;
        mouse_device.di_mouse_state.buttons.fill(0);
        mouse_device.normalized_lx = 0.0;
        mouse_device.normalized_ly = 0.0;
        mouse_device.normalized_lz = 0.0;

        let multi_device = unsafe { pad_device.virtual_multi_device.as_mut() };
        let mouse_bits = mouse_device
            .virtual_input_data
            .dynamic_bitset
            .as_slice_mut();
        let multi_bits = multi_device
            .virtual_input_data
            .dynamic_bitset
            .as_slice_mut();
        if mouse_bits.len() == multi_bits.len() {
            for (m_word, v_word) in mouse_bits.iter_mut().zip(multi_bits.iter_mut()) {
                *v_word &= !*m_word;
                *m_word = 0;
            }
        } else {
            mouse_bits.fill(0);
        }

        let mouse_analog = &mut mouse_device.virtual_input_data.analog_key_info.vector;
        let multi_analog = &mut multi_device.virtual_input_data.analog_key_info.vector;
        if mouse_analog.len() == multi_analog.len() {
            for i in 0..mouse_analog.len() {
                if let Some(m_val) = mouse_analog.get_mut(i)
                    && *m_val != 0.0
                {
                    if let Some(v_val) = multi_analog.get_mut(i) {
                        *v_val = 0.0;
                    }
                    *m_val = 0.0;
                }
            }
        } else {
            for i in 0..mouse_analog.len() {
                if let Some(m_val) = mouse_analog.get_mut(i) {
                    *m_val = 0.0;
                }
            }
        }
    }

    if let Some(in_game_pad) = pad_man.get_in_game_pad_mut() {
        clear_pad_mouse_bindings(in_game_pad);
    }
    if let Some(menu_pad) = pad_man.get_menu_viewer_pad_mut() {
        clear_pad_mouse_bindings(menu_pad);
    }
}

fn clear_pad_mouse_bindings(pad: &mut CSPad) {
    clear_digital_key(pad, UserInputKey::MouseMovementX);
    clear_digital_key(pad, UserInputKey::MouseMovementY);
    let key_assign = unsafe { pad.key_assign.as_ref() };
    let bit_cap = digital_bit_capacity(pad);
    let multi_device = unsafe { pad.pad_device.as_mut().virtual_multi_device.as_mut() };
    for pair in key_assign.mouse_button_states_map.iter() {
        if mouse_button_index(pair.second).is_some()
            && pair.first >= 0
            && (pair.first as usize) < bit_cap
        {
            multi_device.set_virtual_digital_state(pair.first as usize, false);
        }
    }
}
