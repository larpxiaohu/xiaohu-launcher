//! Tells the renderer where the title says that a loading screen is up, for `XIAOHU_LOADING_FPS`
//! (`xiaohu_gpu::loading_rest`), build 1.0.2.1 only. Nothing of the title's is changed.

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// The title's own question whether a loading screen is up, and the byte it reads. `+0x21B9D5C`
/// sets it, `+0x21B7024` clears it.
const IS_UP: usize = 0x21B_6FC0;
#[rustfmt::skip]
const IS_UP_CODE: [u8; 12] = [
    0x8A, 0x05, 0x8A, 0x04, 0xF7, 0x04, // mov al, [the byte]
    0x84, 0xC0,                         // test al, al
    0x0F, 0x95, 0xC0,                   // setne al
    0xC3,                               // ret
];
const SCREEN: usize = 0x712_7450;

/// # Safety
/// `base` is the mapped title image, never unmapped.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if !xiaohu_gpu::loading_rest::on() {
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        tracing::info!("loading screen: not known in this build (1.0.2.1 only), it goes at full speed");
        return;
    }
    // SAFETY: inside the code of the retail image, by its hash.
    if unsafe { std::slice::from_raw_parts((base + IS_UP) as *const u8, IS_UP_CODE.len()) } != IS_UP_CODE {
        tracing::warn!("loading screen: title+{IS_UP:#x} is not the code expected, it goes at full speed");
        return;
    }
    // SAFETY: a byte of the title's own data, by the code just compared.
    unsafe { xiaohu_gpu::loading_rest::watch(base + SCREEN) };
    tracing::info!("loading screen: its pictures are held back to a screen's rate (XIAOHU_LOADING_FPS)");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_question_reads_the_byte_we_read() {
        let far = i32::from_le_bytes(IS_UP_CODE[2..6].try_into().unwrap());
        assert_eq!(IS_UP + 6 + far as usize, SCREEN);
    }
}
