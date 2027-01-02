//! Turns other sounds down while Ferron speaks.
//!
//! Only the running streams change, not the volume that apps or the sound settings remember.
//! The list of changed streams is kept in a file, so they can be restored after a crash.
use serde_json::Value;
use std::{
    env, fs,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

/// How much of the other sounds is left.
const LEVEL: f64 = 0.18;
const STEPS: usize = 5;

/// The streams this process turned down. Locked while volumes move.
static DUCKED: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static OVER: AtomicBool = AtomicBool::new(false);

struct Stream {
    id: u64,
    volumes: Vec<f64>,
}

fn file() -> Option<PathBuf> {
    Some(PathBuf::from(env::var_os("XDG_RUNTIME_DIR")?).join("ferron-ducked"))
}

/// Running playback, except Ferron's own voice.
fn parse(dump: &Value, running: bool) -> Vec<Stream> {
    dump.as_array()
        .into_iter()
        .flatten()
        .filter_map(|node| {
            let info = &node["info"];
            let props = &info["props"];
            if props["media.class"] != "Stream/Output/Audio"
                || props["application.name"] == "pw-play"
                || running && info["state"] != "running"
            {
                return None;
            }
            let volumes: Vec<f64> = info["params"]["Props"]
                .as_array()?
                .iter()
                .find_map(|p| p["channelVolumes"].as_array())?
                .iter()
                .filter_map(Value::as_f64)
                .collect();
            (!volumes.is_empty()).then_some(Stream {
                id: node["id"].as_u64()?,
                volumes,
            })
        })
        .collect()
}

fn streams(running: bool) -> Vec<Stream> {
    let output = Command::new("timeout")
        .args(["2", "pw-dump"])
        .stderr(Stdio::null())
        .output();
    output
        .ok()
        .and_then(|o| serde_json::from_slice(&o.stdout).ok())
        .map(|dump| parse(&dump, running))
        .unwrap_or_default()
}

/// Soft volumes come on top of the remembered ones and are never saved.
fn set(stream: &Stream, level: f64) {
    let volumes: Vec<_> = stream
        .volumes
        .iter()
        .map(|v| format!("{:.6}", v * level))
        .collect();
    let _ = Command::new("timeout")
        .args(["2", "pw-cli", "set-param", &stream.id.to_string(), "Props"])
        .arg(format!("{{ softVolumes: [ {} ] }}", volumes.join(", ")))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn fade(streams: &[Stream], from: f64, to: f64, stop: impl Fn() -> bool) {
    for step in 1..=STEPS {
        if streams.is_empty() || stop() {
            return;
        }
        for stream in streams {
            set(stream, from + (to - from) * step as f64 / STEPS as f64);
        }
        thread::sleep(Duration::from_millis(25));
    }
}

/// Call this for every sentence, because music can start in between.
pub fn lower() {
    thread::spawn(|| {
        let mut ducked = DUCKED.lock().unwrap();
        if OVER.load(Ordering::SeqCst) {
            return;
        }
        let new: Vec<_> = streams(true)
            .into_iter()
            .filter(|s| !ducked.contains(&s.id))
            .collect();
        if new.is_empty() {
            return;
        }
        ducked.extend(new.iter().map(|s| s.id));
        // Another voice may have been interrupted just now. Its streams belong to this one.
        let mut ids = ducked.clone();
        ids.extend(saved().map(|(_, ids)| ids).unwrap_or_default());
        ids.sort_unstable();
        ids.dedup();
        *ducked = ids;
        if let Some(path) = file() {
            let list: Vec<_> = ducked.iter().map(u64::to_string).collect();
            let _ = fs::write(path, format!("{} {}", std::process::id(), list.join(" ")));
        }
        fade(&new, 1., LEVEL, || OVER.load(Ordering::SeqCst));
    });
}

fn saved() -> Option<(u32, Vec<u64>)> {
    let text = fs::read_to_string(file()?).ok()?;
    let mut parts = text.split_whitespace();
    Some((
        parts.next()?.parse().ok()?,
        parts.filter_map(|p| p.parse().ok()).collect(),
    ))
}

/// Brings everything back that this process turned down.
pub fn restore() {
    OVER.store(true, Ordering::SeqCst);
    let ducked = DUCKED.lock().unwrap();
    // A newer voice took over.
    if ducked.is_empty() || saved().is_none_or(|(owner, _)| owner != std::process::id()) {
        return;
    }
    raise(&ducked);
}

/// Repairs the volume after Ferron was stopped in the middle of a sentence.
pub fn recover() {
    if let Some((owner, ids)) = saved()
        && !PathBuf::from(format!("/proc/{owner}")).exists()
    {
        raise(&ids);
    }
}

fn raise(ids: &[u64]) {
    let streams: Vec<_> = streams(false)
        .into_iter()
        .filter(|s| ids.contains(&s.id))
        .collect();
    fade(&streams, LEVEL, 1., || false);
    if let Some(path) = file() {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finds_other_playing_streams() {
        let node = |id: u64, class: &str, app: &str, state: &str| {
            json!({"id": id, "info": {"state": state,
                "props": {"media.class": class, "application.name": app},
                "params": {"Props": [{"channelVolumes": [0.5, 0.4]}, {"params": []}]}}})
        };
        let dump = json!([
            node(1, "Stream/Output/Audio", "Brave", "running"),
            node(2, "Stream/Output/Audio", "pw-play", "running"),
            node(3, "Stream/Input/Audio", "Recorder", "running"),
            node(4, "Stream/Output/Audio", "Music", "idle"),
            {"id": 5, "info": null}
        ]);
        let found = parse(&dump, true);
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].id, &found[0].volumes[..]), (1, &[0.5, 0.4][..]));
        assert_eq!(parse(&dump, false).len(), 2);
        assert!(parse(&json!({}), true).is_empty());
    }
}
