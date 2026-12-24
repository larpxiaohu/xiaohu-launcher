pub(super) fn active_layout() -> usize {
    use windows_sys::Win32::UI::{
        Input::KeyboardAndMouse::GetKeyboardLayout,
        WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
    };
    // The movie loader can be on a different thread from the game window.
    unsafe {
        GetKeyboardLayout(GetWindowThreadProcessId(
            GetForegroundWindow(),
            std::ptr::null_mut(),
        )) as usize
    }
}

/// The legend of `vk` on the keyboard of `layout`. A letter `draws` refuses
/// (no font of the caps has a Thai or Hindi one) is not used: the key then has
/// the Latin legend those keyboards print beside it.
pub(super) fn printed_key(
    vk: u8,
    layout: usize,
    draws: &dyn Fn(&str) -> bool,
) -> Option<String> {
    key_with_layout(
        vk,
        |vk| unshifted_key(vk, layout),
        draws,
        || named_key(vk, layout),
    )
}

pub(super) fn key_with_layout(
    vk: u8,
    translate: impl FnOnce(u8) -> Option<String>,
    draws: &dyn Fn(&str) -> bool,
    named: impl FnOnce() -> Option<String>,
) -> Option<String> {
    if (vk.is_ascii_uppercase() || vk.is_ascii_digit() || matches!(vk, 0xBA..=0xE2))
        && let Some(text) = translate(vk)
    {
        let text = if vk.is_ascii_uppercase() {
            text.to_uppercase()
        } else {
            text
        };
        if draws(&text) {
            return Some(text);
        }
    }
    super::key_label(vk).map(str::to_owned).or_else(named)
}

fn unshifted_key(vk: u8, layout: usize) -> Option<String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MAPVK_VK_TO_VSC, MapVirtualKeyExW, ToUnicodeEx,
    };
    let mut buf = [0u16; 8];
    // No modifiers. Flag 4 preserves the player's pending dead-key state.
    let n = unsafe {
        let scan = MapVirtualKeyExW(vk.into(), MAPVK_VK_TO_VSC, layout as _);
        ToUnicodeEx(
            vk.into(),
            scan,
            [0u8; 256].as_ptr(),
            buf.as_mut_ptr(),
            8,
            4,
            layout as _,
        )
    };
    let len = (n.unsigned_abs() as usize).min(buf.len());
    (len != 0).then(|| String::from_utf16_lossy(&buf[..len]))
}

fn named_key(vk: u8, layout: usize) -> Option<String> {
    let mut name = [0u16; 64];
    // Extended keys carry E0 in the high scan byte and bit 24 in a key message.
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyNameTextW, MAPVK_VK_TO_VSC_EX, MapVirtualKeyExW,
    };
    let scan = unsafe { MapVirtualKeyExW(vk.into(), MAPVK_VK_TO_VSC_EX, layout as _) };
    if scan != 0 {
        let lparam = ((scan & 0xff) << 16) | (u32::from(scan >> 8 == 0xe0) << 24);
        let n = unsafe { GetKeyNameTextW(lparam as i32, name.as_mut_ptr(), 64) };
        if n > 0 {
            return Some(String::from_utf16_lossy(&name[..n as usize]));
        }
    }
    match vk {
        0x60..=0x69 => Some(format!("Num{}", vk - 0x60)),
        0x08..=0xFE => Some(format!("VK {vk:02X}")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn azerty_caps_use_the_unmodified_legend_of_the_captured_vk() {
        // US Q and W positions produce VK_A and VK_Z on French keyboards.
        // Windows still reports VK_1 and VK_2 for the French number row.
        let french = |vk| {
            Some(
                match vk {
                    b'A' => "a",
                    b'Z' => "z",
                    b'1' => "&",
                    b'2' => "é",
                    0xDE => "²",
                    _ => return None,
                }
                .to_owned(),
            )
        };
        for (vk, label) in [
            (b'A', "A"),
            (b'Z', "Z"),
            (b'1', "&"),
            (b'2', "é"),
            (0xDE, "²"),
        ] {
            assert_eq!(
                super::key_with_layout(vk, french, &|_| true, || None).as_deref(),
                Some(label)
            );
        }
    }

    #[test]
    fn a_legend_no_font_draws_gives_way_to_the_latin_one() {
        // Two characters, one of them drawn: not enough.
        let hindi = |vk| {
            Some(
                match vk {
                    b'F' => "\u{0E1F}",
                    b'K' => "a\u{0915}",
                    b'Q' => "\u{0444}",
                    b'5' => "\u{0E16}",
                    _ => "\u{0E27}",
                }
                .to_owned(),
            )
        };
        let draws =
            |text: &str| !text.to_lowercase().chars().any(|c| ('\u{0900}'..'\u{0F00}').contains(&c));
        for (vk, label) in [
            (b'F', "F"),
            (b'K', "K"),
            // Cyrillic is drawn: it stays, in upper case.
            (b'Q', "\u{0424}"),
            (b'5', "5"),
            // A sign's key has no Latin legend of ours: its name.
            (0xBA, "named"),
        ] {
            assert_eq!(
                super::key_with_layout(vk, hindi, &draws, || Some("named".to_owned())).as_deref(),
                Some(label)
            );
        }
    }
}
