//! Linux Xorg/Wayland hardware keycode (evdev + 8) to QEMU QNUM (XT Set-1) scancode table.
//!
//! Hardware-scancode forwarding ensures German ISO layouts (`ä`, `ö`, `ü`, `ß`, `< > |`,
//! `AltGr + Q = @`, `AltGr + E = €`) work identically in both Linux and Windows guests.

/// QNUM scancode for Right Control, used as the clear mouse & keyboard release key.
pub const QNUM_RIGHT_CTRL: u32 = 0x9d;
pub const QNUM_LEFT_CTRL: u32 = 0x1d;
pub const QNUM_LEFT_ALT: u32 = 0x38;
pub const QNUM_DELETE: u32 = 0xd3;

/// GTK/XKB hardware keycode for Right Control on Linux (`KEY_RIGHTCTRL` = 97, + 8 = 105).
pub const GTK_KEYCODE_RIGHT_CTRL: u32 = 105;

#[rustfmt::skip]
const XORGEVDEV_TO_QNUM: &[u16] = &[
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // 0..7   unused
    0x00, // 8   KEY_RESERVED
    0x01, // 9   KEY_ESC
    0x02, // 10  KEY_1
    0x03, // 11  KEY_2
    0x04, // 12  KEY_3
    0x05, // 13  KEY_4
    0x06, // 14  KEY_5
    0x07, // 15  KEY_6
    0x08, // 16  KEY_7
    0x09, // 17  KEY_8
    0x0a, // 18  KEY_9
    0x0b, // 19  KEY_0
    0x0c, // 20  KEY_MINUS (DE: ß)
    0x0d, // 21  KEY_EQUAL (DE: ´)
    0x0e, // 22  KEY_BACKSPACE
    0x0f, // 23  KEY_TAB
    0x10, // 24  KEY_Q (DE AltGr: @)
    0x11, // 25  KEY_W
    0x12, // 26  KEY_E (DE AltGr: €)
    0x13, // 27  KEY_R
    0x14, // 28  KEY_T
    0x15, // 29  KEY_Y (DE: Z)
    0x16, // 30  KEY_U
    0x17, // 31  KEY_I
    0x18, // 32  KEY_O
    0x19, // 33  KEY_P
    0x1a, // 34  KEY_LEFTBRACE (DE: ü)
    0x1b, // 35  KEY_RIGHTBRACE (DE: +)
    0x1c, // 36  KEY_ENTER
    0x1d, // 37  KEY_LEFTCTRL
    0x1e, // 38  KEY_A
    0x1f, // 39  KEY_S
    0x20, // 40  KEY_D
    0x21, // 41  KEY_F
    0x22, // 42  KEY_G
    0x23, // 43  KEY_H
    0x24, // 44  KEY_J
    0x25, // 45  KEY_K
    0x26, // 46  KEY_L
    0x27, // 47  KEY_SEMICOLON (DE: ö)
    0x28, // 48  KEY_APOSTROPHE (DE: ä)
    0x29, // 49  KEY_GRAVE (DE: ^)
    0x2a, // 50  KEY_LEFTSHIFT
    0x2b, // 51  KEY_BACKSLASH (DE: #)
    0x2c, // 52  KEY_Z (DE: Y)
    0x2d, // 53  KEY_X
    0x2e, // 54  KEY_C
    0x2f, // 55  KEY_V
    0x30, // 56  KEY_B
    0x31, // 57  KEY_N
    0x32, // 58  KEY_M
    0x33, // 59  KEY_COMMA
    0x34, // 60  KEY_DOT
    0x35, // 61  KEY_SLASH (DE: -)
    0x36, // 62  KEY_RIGHTSHIFT
    0x37, // 63  KEY_KPASTERISK
    0x38, // 64  KEY_LEFTALT
    0x39, // 65  KEY_SPACE
    0x3a, // 66  KEY_CAPSLOCK
    0x3b, // 67  KEY_F1
    0x3c, // 68  KEY_F2
    0x3d, // 69  KEY_F3
    0x3e, // 70  KEY_F4
    0x3f, // 71  KEY_F5
    0x40, // 72  KEY_F6
    0x41, // 73  KEY_F7
    0x42, // 74  KEY_F8
    0x43, // 75  KEY_F9
    0x44, // 76  KEY_F10
    0x45, // 77  KEY_NUMLOCK
    0x46, // 78  KEY_SCROLLLOCK
    0x47, // 79  KEY_KP7
    0x48, // 80  KEY_KP8
    0x49, // 81  KEY_KP9
    0x4a, // 82  KEY_KPMINUS
    0x4b, // 83  KEY_KP4
    0x4c, // 84  KEY_KP5
    0x4d, // 85  KEY_KP6
    0x4e, // 86  KEY_KPPLUS
    0x4f, // 87  KEY_KP1
    0x50, // 88  KEY_KP2
    0x51, // 89  KEY_KP3
    0x52, // 90  KEY_KP0
    0x53, // 91  KEY_KPDOT
    0x54, // 92  unnamed
    0x76, // 93  KEY_ZENKAKUHANKAKU
    0x56, // 94  KEY_102ND (DE ISO: < > |)
    0x57, // 95  KEY_F11
    0x58, // 96  KEY_F12
    0x73, // 97  KEY_RO
    0x78, // 98  KEY_KATAKANA
    0x77, // 99  KEY_HIRAGANA
    0x79, // 100 KEY_HENKAN
    0x70, // 101 KEY_KATAKANAHIRAGANA
    0x7b, // 102 KEY_MUHENKAN
    0x5c, // 103 KEY_KPJPCOMMA
    0x9c, // 104 KEY_KPENTER
    0x9d, // 105 KEY_RIGHTCTRL
    0xb5, // 106 KEY_KPSLASH
    0x54, // 107 KEY_SYSRQ
    0xb8, // 108 KEY_RIGHTALT (DE: AltGr)
    0x5b, // 109 KEY_LINEFEED
    0xc7, // 110 KEY_HOME
    0xc8, // 111 KEY_UP
    0xc9, // 112 KEY_PAGEUP
    0xcb, // 113 KEY_LEFT
    0xcd, // 114 KEY_RIGHT
    0xcf, // 115 KEY_END
    0xd0, // 116 KEY_DOWN
    0xd1, // 117 KEY_PAGEDOWN
    0xd2, // 118 KEY_INSERT
    0xd3, // 119 KEY_DELETE
    0xef, // 120 KEY_MACRO
    0xa0, // 121 KEY_MUTE
    0xae, // 122 KEY_VOLUMEDOWN
    0xb0, // 123 KEY_VOLUMEUP
    0xde, // 124 KEY_POWER
    0x59, // 125 KEY_KPEQUAL
    0xce, // 126 KEY_KPPLUSMINUS
    0xc6, // 127 KEY_PAUSE
    0x8b, // 128 KEY_SCALE
    0x7e, // 129 KEY_KPCOMMA
    0x72, // 130 KEY_HANGEUL
    0x71, // 131 KEY_HANJA
    0x7d, // 132 KEY_YEN
    0xdb, // 133 KEY_LEFTMETA
    0xdc, // 134 KEY_RIGHTMETA
    0xdd, // 135 KEY_COMPOSE
];

/// Translate a Linux GTK4/XKB hardware keycode into a QEMU QNUM scancode.
pub fn gtk_keycode_to_qnum(keycode: u32) -> Option<u32> {
    let qnum = *XORGEVDEV_TO_QNUM.get(keycode as usize)?;
    (qnum != 0).then_some(u32::from(qnum))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn german_iso_and_altgr_scancodes() {
        // ß (KEY_MINUS = evdev 12 -> xkb 20)
        assert_eq!(gtk_keycode_to_qnum(20), Some(0x0c));
        // ü (KEY_LEFTBRACE = evdev 26 -> xkb 34)
        assert_eq!(gtk_keycode_to_qnum(34), Some(0x1a));
        // ö (KEY_SEMICOLON = evdev 39 -> xkb 47)
        assert_eq!(gtk_keycode_to_qnum(47), Some(0x27));
        // ä (KEY_APOSTROPHE = evdev 40 -> xkb 48)
        assert_eq!(gtk_keycode_to_qnum(48), Some(0x28));
        // < > | (KEY_102ND = evdev 86 -> xkb 94)
        assert_eq!(gtk_keycode_to_qnum(94), Some(0x56));
        // AltGr (KEY_RIGHTALT = evdev 100 -> xkb 108)
        assert_eq!(gtk_keycode_to_qnum(108), Some(0xb8));
        // Q (@ with AltGr) and E (€ with AltGr)
        assert_eq!(gtk_keycode_to_qnum(24), Some(0x10));
        assert_eq!(gtk_keycode_to_qnum(26), Some(0x12));
        // Right Ctrl release key
        assert_eq!(
            gtk_keycode_to_qnum(GTK_KEYCODE_RIGHT_CTRL),
            Some(QNUM_RIGHT_CTRL)
        );
    }
}
