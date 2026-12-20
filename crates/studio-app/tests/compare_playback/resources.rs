// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::*;

fn visible_bytes(dir: &Path) -> std::io::Result<u64> {
    let mut total = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        match entry.metadata() {
            Ok(m) if m.is_dir() => total += visible_bytes(&entry.path())?,
            Ok(m) if m.is_file() => total += m.len(),
            Ok(_) => {}
            // The journal and index writers rename their staging files.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

#[cfg(unix)]
fn rss() -> (u64, u64) {
    let output = std::process::Command::new("ps")
        .args(["-Aww", "-o", "pid=,ppid=,rss=,args="])
        .output()
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(output.status.success());
    let id = std::process::id().to_string();
    let mut app = 0;
    let mut workers = 0;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut fields = line.split_whitespace();
        let (pid, parent) = (fields.next(), fields.next());
        let Some(kib) = fields.next().and_then(|n| n.parse::<u64>().ok()) else {
            continue;
        };
        if pid == Some(&id) {
            app = kib;
        } else if parent == Some(&id) && line.contains(ENGINE_NAME) {
            workers += kib;
        }
    }
    assert!(app > 0);
    (app, workers)
}

/// Sample outside the draw loop. Stop when the UI drops its sender, including on panic.
pub(super) fn sample(dir: &Path, stop: &Receiver<()>) -> serde_json::Value {
    let mut disk = 0;
    let mut samples = 0;
    #[cfg(unix)]
    let mut peak = (0, 0, 0);
    loop {
        disk = disk.max(visible_bytes(dir).unwrap_or_else(|e| unreachable!("{e}")));
        samples += 1;
        #[cfg(unix)]
        {
            let (app, workers) = rss();
            peak = (
                peak.0.max(app),
                peak.1.max(workers),
                peak.2.max(app + workers),
            );
        }
        if stop.recv_timeout(Duration::from_millis(200)) != Err(mpsc::RecvTimeoutError::Timeout) {
            break;
        }
    }
    #[cfg(unix)]
    let memory = {
        assert!(peak.1 > 0, "no engine sampled");
        serde_json::json!({"app":peak.0,"engine_children":peak.1,"combined":peak.2})
    };
    #[cfg(not(unix))]
    let memory = serde_json::Value::Null;
    serde_json::json!({"samples":samples,"peak_rss_kib":memory,"peak_visible_bytes":disk})
}
