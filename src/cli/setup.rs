//! `ifa setup`: run the doctor checks until the phone is ready, always as
//! text for a person.

use std::io::{BufRead, IsTerminal, Write};

use serde_json::{Value, json};

use crate::i18n::t;

pub async fn run(flag: Option<&str>, fix_wifi: bool) -> i32 {
    let udid = match crate::usbmux::select_phone(flag).await {
        Ok(u) => u,
        Err(f) => return super::print_result("setup", &f.to_json(super::elapsed_ms()), false),
    };
    say(&t(
        &format!("{udid} 폰이 ifa를 쓸 준비가 됐는지 확인합니다."),
        &format!("Checking whether the phone {udid} is ready for ifa."),
    ));
    if fix_wifi {
        say(&t(
            "--fix-wifi: USB로 폰의 Wi-Fi 연결·디버깅 설정을 켭니다.",
            "--fix-wifi: turning on the phone's Wi-Fi connection and debugging flags over USB.",
        ));
    }
    loop {
        let v = crate::client::forward(
            &udid,
            "doctor",
            json!({ "fix_wifi": fix_wifi }),
            flag.is_none(),
            super::process_start(),
        )
        .await;
        say(&crate::human::doctor_text(&v));
        if v.get("ready") == Some(&Value::Bool(true)) {
            say(&t("준비됐습니다. `ifa read`로 화면을 읽어 보세요.", "Ready. Try `ifa read` to read the screen."));
            return 0;
        }
        if !std::io::stdin().is_terminal() {
            return 1;
        }
        say(&t(
            "위 항목을 고친 뒤 Enter를 누르면 다시 확인합니다 (그만두려면 q).",
            "Fix the items above, then press Enter to check again (q to quit).",
        ));
        let mut line = String::new();
        match std::io::stdin().lock().read_line(&mut line) {
            Ok(n) if n > 0 && line.trim() != "q" => continue,
            _ => return 1,
        }
    }
}

fn say(text: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{text}");
    let _ = out.flush();
}
