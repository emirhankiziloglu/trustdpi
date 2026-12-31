//! Stremio's own speed limits, raised.
//!
//! Stremio's streaming server (on this computer, port 11470) stops asking for
//! data above 3.67 MB/s and looks for no more peers above 2.62 MB/s, unless
//! its torrent profile is changed. High-bitrate video needs more than that.
//! Measured in December 2026 with four openly licensed films: 3.3–3.9 MB/s
//! with the default profile, 7.5–14 MB/s with "Fast", with the first byte
//! sooner. The limit is Stremio's, not the ISP's, and that traffic never
//! passes TRustDPI's proxy, so the setting is what has to change.
//!
//! The change is made through the server's own settings address while Stremio
//! runs, and in its settings file while it doesn't. What was there before is
//! kept, to be put back.

use serde_json::{Map, Value};
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

const PORT: u16 = 11470;
const TIMEOUT: Duration = Duration::from_secs(3);
/// Something listening on this computer answers at once; Windows spends two
/// seconds on a port where nothing does.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
const HARD_LIMIT: &str = "btDownloadSpeedHardLimit";

/// Stremio's "Default" and "Fast" torrent profiles.
const PROFILES: [(&str, u64, u64); 6] = [
    ("btMaxConnections", 55, 200),
    ("btHandshakeTimeout", 20_000, 20_000),
    ("btRequestTimeout", 4_000, 4_000),
    ("btDownloadSpeedSoftLimit", 2_621_440, 39_321_600),
    (HARD_LIMIT, 3_670_016, 39_321_600),
    ("btMinPeersForStable", 5, 10),
];

fn default_profile() -> Map<String, Value> {
    PROFILES.iter().map(|(k, d, _)| (k.to_string(), (*d).into())).collect()
}

fn fast_profile() -> Map<String, Value> {
    PROFILES.iter().map(|(k, _, f)| (k.to_string(), (*f).into())).collect()
}

/// Where Stremio's settings are: its server's port and its settings file.
pub struct Stremio {
    port: u16,
    file: Option<PathBuf>,
}

impl Stremio {
    pub fn here() -> Self {
        let folder = if cfg!(windows) {
            std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("stremio"))
        } else if cfg!(target_os = "macos") {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
        } else {
            None
        };
        Stremio { port: PORT, file: folder.map(|d| d.join("stremio-server").join("server-settings.json")) }
    }

    /// Raise the limits. The profile to put back later, or none when the
    /// limits were already this high. With `only_default`, a profile the user
    /// picked in Stremio is left alone.
    pub fn boost(&self, only_default: bool) -> Result<Option<Map<String, Value>>, String> {
        let now = self.read()?;
        let high_enough = now.get(HARD_LIMIT).and_then(Value::as_u64) >= fast_profile()[HARD_LIMIT].as_u64();
        if high_enough || (only_default && now != default_profile()) {
            return Ok(None);
        }
        self.write(&fast_profile())?;
        Ok(Some(now))
    }

    /// Put `previous` back, unless the profile was changed in Stremio since.
    pub fn restore(&self, previous: &Map<String, Value>) -> Result<(), String> {
        if self.read()? == fast_profile() {
            self.write(previous)?;
        }
        Ok(())
    }

    fn serving(&self) -> Result<bool, String> {
        match TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)), CONNECT_TIMEOUT) {
            Ok(_) => Ok(true),
            Err(e) if matches!(e.kind(), ErrorKind::ConnectionRefused | ErrorKind::TimedOut) => Ok(false),
            Err(e) => Err(format!("Stremio: {e}")),
        }
    }

    /// The torrent profile's values as they are now.
    fn read(&self) -> Result<Map<String, Value>, String> {
        let all = if self.serving()? { self.ask(None)?["values"].take() } else { self.read_file()? };
        PROFILES.iter().map(|(k, _, _)| all.get(*k).filter(|v| v.is_u64()).map(|v| (k.to_string(), v.clone()))).collect::<Option<_>>().ok_or_else(|| "Stremio: no torrent settings found".into())
    }

    fn write(&self, profile: &Map<String, Value>) -> Result<(), String> {
        if self.serving()? {
            let answer = self.ask(Some(profile))?;
            return if answer["success"] == true { Ok(()) } else { Err("Stremio didn't take the settings".into()) };
        }
        let mut all = self.read_file()?;
        let map = all.as_object_mut().ok_or("Stremio: its settings file is unreadable")?;
        map.extend(profile.clone());
        let file = self.file.as_ref().ok_or("Stremio wasn't found")?;
        let tmp = file.with_extension("json.trustdpi");
        let text = serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, file)).map_err(|e| format!("Stremio: {e}"))
    }

    fn read_file(&self) -> Result<Value, String> {
        let file = self.file.as_ref().ok_or("Stremio wasn't found")?;
        let text = std::fs::read_to_string(file).map_err(|e| match e.kind() {
            ErrorKind::NotFound => "Stremio wasn't found on this computer".to_string(),
            _ => format!("Stremio: {e}"),
        })?;
        serde_json::from_str(&text).map_err(|e| format!("Stremio: {e}"))
    }

    /// The server's settings (none), or its answer to new ones.
    fn ask(&self, change: Option<&Map<String, Value>>) -> Result<Value, String> {
        let url = format!("http://127.0.0.1:{}/settings", self.port);
        // A thread of its own: the caller may already be inside a runtime.
        std::thread::scope(|s| {
            s.spawn(|| {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
                rt.block_on(async {
                    let client = reqwest::Client::builder().no_proxy().timeout(TIMEOUT).build()?;
                    let request = match change {
                        Some(c) => client.post(&url).json(c),
                        None => client.get(&url),
                    };
                    request.send().await?.error_for_status()?.json::<Value>().await
                })
                .map_err(|e: reqwest::Error| format!("Stremio: {e}"))
            })
            .join()
            .unwrap_or_else(|_| Err("Stremio: couldn't be asked".into()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Stremio that isn't running (nothing listens on the port), with this
    /// profile in its settings file.
    fn closed(name: &str, profile: Map<String, Value>) -> Stremio {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let dir = std::env::temp_dir().join(format!("trustdpi-stremio-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("server-settings.json");
        let mut all = profile;
        all.insert("cacheSize".into(), 5.into());
        std::fs::write(&file, serde_json::to_string(&all).unwrap()).unwrap();
        Stremio { port, file: Some(file) }
    }

    #[test]
    fn raised_and_put_back_without_touching_other_settings() {
        let s = closed("roundtrip", default_profile());
        let before = s.boost(false).unwrap().expect("changed");
        assert_eq!(s.read().unwrap(), fast_profile());
        assert_eq!(s.read_file().unwrap()["cacheSize"], 5);
        // Again: nothing to do, so the profile to put back isn't replaced.
        assert_eq!(s.boost(false).unwrap(), None);
        s.restore(&before).unwrap();
        assert_eq!(s.read().unwrap(), default_profile());
        assert_eq!(s.read_file().unwrap()["cacheSize"], 5);
    }

    #[test]
    fn a_profile_picked_in_stremio_stays() {
        let mut own = default_profile();
        own.insert(HARD_LIMIT.into(), 5_000_000.into());
        let s = closed("own", own.clone());
        assert_eq!(s.boost(true).unwrap(), None);
        s.restore(&default_profile()).unwrap();
        assert_eq!(s.read().unwrap(), own);

        let mut faster = fast_profile();
        faster.insert(HARD_LIMIT.into(), 78_643_200.into());
        let s = closed("faster", faster.clone());
        assert_eq!(s.boost(false).unwrap(), None);
        assert_eq!(s.read().unwrap(), faster);
    }

    #[test]
    fn without_stremio_it_says_so() {
        let mut s = closed("gone", default_profile());
        s.file = Some(std::env::temp_dir().join("trustdpi-no-such-stremio/server-settings.json"));
        assert!(s.boost(false).unwrap_err().contains("wasn't found"));
    }

    /// Against a real, separate Stremio server:
    /// `STREMIO_TEST_PORT=11471 cargo test live_server -- --ignored`
    #[test]
    #[ignore]
    fn live_server() {
        let port = std::env::var("STREMIO_TEST_PORT").unwrap().parse().unwrap();
        assert_ne!(port, PORT, "not the user's own Stremio");
        let s = Stremio { port, file: None };
        s.write(&default_profile()).unwrap();
        let before = s.boost(true).unwrap().expect("changed");
        assert_eq!(s.read().unwrap(), fast_profile());
        s.restore(&before).unwrap();
        assert_eq!(s.read().unwrap(), default_profile());
    }
}
