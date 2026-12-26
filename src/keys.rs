//! 键盘注入：默认 F10 → N（星际2 中文客户端 投降）
use std::thread::sleep;
use std::time::Duration;
use winapi::um::winuser::{
    SendInput, INPUT, INPUT_KEYBOARD, KEYEVENTF_KEYUP,
    VK_ESCAPE, VK_F1, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_F10,
    VK_F11, VK_F12, VK_RETURN, VK_SPACE, VK_TAB,
};

pub fn vk_of(name: &str) -> Option<u16> {
    let n = name.trim().to_ascii_uppercase();
    let v: u16 = match n.as_str() {
        "F1" => VK_F1 as u16,
        "F2" => VK_F2 as u16,
        "F3" => VK_F3 as u16,
        "F4" => VK_F4 as u16,
        "F5" => VK_F5 as u16,
        "F6" => VK_F6 as u16,
        "F7" => VK_F7 as u16,
        "F8" => VK_F8 as u16,
        "F9" => VK_F9 as u16,
        "F10" => VK_F10 as u16,
        "F11" => VK_F11 as u16,
        "F12" => VK_F12 as u16,
        "ENTER" | "RETURN" => VK_RETURN as u16,
        "ESC" | "ESCAPE" => VK_ESCAPE as u16,
        "SPACE" => VK_SPACE as u16,
        "TAB" => VK_TAB as u16,
        _ => {
            let b = n.as_bytes();
            if b.len() == 1 && (b[0].is_ascii_uppercase() || b[0].is_ascii_digit()) {
                return Some(b[0] as u16);
            }
            return None;
        }
    };
    Some(v)
}

unsafe fn key(vk: u16, up: bool) {
    let mut inp: INPUT = std::mem::zeroed();
    inp.type_ = INPUT_KEYBOARD;
    {
        let ki = inp.u.ki_mut();
        ki.wVk = vk;
        ki.wScan = 0;
        ki.dwFlags = if up { KEYEVENTF_KEYUP } else { 0 };
        ki.time = 0;
        ki.dwExtraInfo = 0;
    }
    SendInput(1, &mut inp, std::mem::size_of::<INPUT>() as i32);
}

unsafe fn tap(vk: u16) {
    key(vk, false);
    sleep(Duration::from_millis(45));
    key(vk, true);
}

/// spec 形如 "F10,N"；返回实际按下的键名
pub fn send_sequence(spec: &str, delay_ms: u64) -> Result<Vec<String>, String> {
    let mut done = Vec::new();
    for (i, tok) in spec.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).enumerate() {
        let vk = vk_of(tok).ok_or_else(|| format!("无法识别的按键: {}", tok))?;
        if i > 0 {
            sleep(Duration::from_millis(delay_ms));
        }
        unsafe { tap(vk) };
        done.push(tok.to_ascii_uppercase());
    }
    Ok(done)
}
