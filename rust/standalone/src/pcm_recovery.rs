//! Recover from ALSA keeping streams open on a removed device.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::FileTypeExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Sample on the foreground thread, away from the audio and device owners.
pub(crate) struct PcmRecovery {
    next_check: Instant,
    locations: BTreeMap<String, PathBuf>,
    previously_ready: BTreeSet<String>,
}

impl PcmRecovery {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            next_check: now,
            locations: BTreeMap::new(),
            previously_ready: BTreeSet::new(),
        }
    }

    /// Restart after the same stale PCM endpoints have replacements on two scans.
    pub(crate) fn restart_due(
        &mut self,
        now: Instant,
        descriptors: &Path,
        sound_class: &Path,
        devices: &Path,
    ) -> bool {
        if now < self.next_check {
            return false;
        }
        self.next_check = now + Duration::from_secs(1);
        let Ok(descriptors) = fs::read_dir(descriptors) else {
            self.previously_ready.clear();
            return false;
        };
        let mut open = BTreeSet::new();
        let mut stale = BTreeSet::new();
        for target in descriptors
            .flatten()
            .filter_map(|entry| fs::read_link(entry.path()).ok())
        {
            let Some(target) = target
                .to_str()
                .and_then(|name| name.strip_prefix("/dev/snd/"))
            else {
                continue;
            };
            let (name, set) = match target.strip_suffix(" (deleted)") {
                Some(name) => (name, &mut stale),
                None => (target, &mut open),
            };
            if pcm_endpoint(name).is_some() {
                set.insert(name.to_owned());
            }
        }

        self.locations
            .retain(|name, _| open.contains(name) || stale.contains(name));
        for name in open.difference(&stale) {
            if let Some(location) = sound_location(sound_class, name) {
                self.locations.insert(name.clone(), location);
            }
        }
        // The managed controller attempts initial RF activation once. Restarting
        // while the hardware is absent can leave the new process alive without RF.
        let ready = !stale.is_empty()
            && stale.iter().all(|name| {
                self.locations
                    .get(name)
                    .is_some_and(|location| replacement_ready(sound_class, devices, name, location))
            });
        let confirmed = ready && stale == self.previously_ready;
        self.previously_ready = if ready { stale } else { BTreeSet::new() };
        confirmed
    }
}

/// Decode the ALSA device number and direction independently of its card index.
fn pcm_endpoint(name: &str) -> Option<&str> {
    let (card, endpoint) = name.strip_prefix("pcmC")?.split_once('D')?;
    let device = endpoint.strip_suffix(['c', 'p'])?;
    [card, device]
        .into_iter()
        .all(|number| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
        .then_some(endpoint)
}

/// Resolve the physical sound interface above its volatile `cardN/pcmC…` directory.
fn sound_location(sound_class: &Path, name: &str) -> Option<PathBuf> {
    sound_class.join(name).join("../..").canonicalize().ok()
}

fn replacement_ready(sound_class: &Path, devices: &Path, name: &str, location: &Path) -> bool {
    let is_device = |name: &str| {
        devices
            .join(name)
            .metadata()
            .is_ok_and(|metadata| metadata.file_type().is_char_device())
    };
    let endpoint = pcm_endpoint(name);
    fs::read_dir(sound_class)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let filename = entry.file_name();
            filename.to_str().is_some_and(|candidate| {
                pcm_endpoint(candidate) == endpoint
                    && sound_location(sound_class, candidate).as_deref() == Some(location)
                    && is_device(candidate)
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        ffi::OsStr,
        os::unix::{ffi::OsStrExt, fs::symlink},
    };

    #[test]
    fn recognizes_only_alsa_pcm_names() {
        for (name, endpoint) in [
            ("pcmC4D31p", Some("31p")),
            ("pcmC31D4c", Some("4c")),
            ("controlC0", None),
            ("pcmC0", None),
            ("pcmC0D", None),
            ("pcmC0D0x", None),
            ("pcmCD0p", None),
            ("pcmCxD0p", None),
            ("pcmC0Dp", None),
            ("pcmC0Dxp", None),
            ("pcmC0D0/pcmC0D0p", None),
        ] {
            assert_eq!(pcm_endpoint(name), endpoint, "{name}");
        }
    }

    #[test]
    fn reset_requires_a_known_location_and_two_good_scans_of_a_real_device() {
        let root =
            std::env::temp_dir().join(format!("rptadv-pcm-early-reset-{}", std::process::id()));
        let devices = root.join("devices");
        let fds = root.join("fds");
        let class = root.join("class");
        fs::create_dir_all(&devices).unwrap();
        fs::create_dir_all(&fds).unwrap();
        fs::create_dir_all(&class).unwrap();
        let capture = root.join("radio/card0/pcmC0D0c");
        fs::create_dir_all(&capture).unwrap();
        symlink(capture, class.join("pcmC0D0c")).unwrap();
        symlink("/dev/snd/pcmC0D0p (deleted)", fds.join("1")).unwrap();
        symlink("/dev/snd/pcmC0D0c", fds.join("2")).unwrap();
        symlink(OsStr::from_bytes(b"/dev/snd/pcmC0\xff"), fds.join("3")).unwrap();
        fs::write(fds.join("4"), []).unwrap();
        symlink("/dev/snd/pcmC5D0c", fds.join("5")).unwrap();
        let unknown = devices.join("pcmC0D0p");
        let replacement = devices.join("pcmC0D0c");
        let start = Instant::now();
        let mut recovery = PcmRecovery::new(start);
        let mut check = |seconds, fds: &Path| {
            recovery.restart_due(start + Duration::from_secs(seconds), fds, &class, &devices)
        };
        symlink("/dev/null", unknown).unwrap();
        assert!(
            !check(0, &fds),
            "an unknown card may have reused the old number"
        );
        assert!(
            !check(1, &fds),
            "capture remains open and the other card is unknown"
        );
        fs::remove_file(fds.join("1")).unwrap();
        fs::remove_file(fds.join("2")).unwrap();
        symlink("/dev/snd/pcmC0D0c (deleted)", fds.join("2")).unwrap();
        fs::write(&replacement, []).unwrap();
        assert!(
            !check(2, &fds),
            "a regular file cannot replace a PCM device"
        );
        fs::remove_file(&replacement).unwrap();
        symlink("/dev/null", &replacement).unwrap();
        assert!(!check(3, &fds), "first observation");
        assert!(!check(4, &root.join("unknown-fds")), "no evidence");
        assert!(!check(5, &fds), "an inconclusive scan broke the sequence");
        assert!(check(6, &fds));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn waits_for_the_same_radio_even_when_alsa_renumbers_its_card() {
        let root = std::env::temp_dir().join(format!("rptadv-pcm-recovery-{}", std::process::id()));
        for dir in [
            "fds",
            "devices",
            "class",
            "radio/card0",
            "other/card0",
            "radio/card4",
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let fds = root.join("fds");
        let devices = root.join("devices");
        let class = root.join("class");
        let set_pcm = |name: &str, card: &str| {
            let entry = root.join(card).join(name);
            fs::create_dir_all(&entry).unwrap();
            symlink(entry, class.join(name)).unwrap();
            symlink("/dev/null", devices.join(name)).unwrap();
        };
        set_pcm("pcmC0D0c", "radio/card0");
        set_pcm("pcmC0D0p", "radio/card0");
        for (fd, name) in [("31", "pcmC0D0c"), ("32", "pcmC0D0p")] {
            symlink(format!("/dev/snd/{name}"), fds.join(fd)).unwrap();
        }
        symlink("/tmp/pcmC0D0p (deleted)", fds.join("33")).unwrap();
        symlink("/dev/snd/controlC0 (deleted)", fds.join("34")).unwrap();
        let start = Instant::now();
        let mut recovery = PcmRecovery::new(start);
        let mut check = |seconds| {
            recovery.restart_due(start + Duration::from_secs(seconds), &fds, &class, &devices)
        };
        assert!(!check(0), "healthy handles");
        for (fd, name) in [("31", "pcmC0D0c"), ("32", "pcmC0D0p")] {
            fs::remove_file(fds.join(fd)).unwrap();
            symlink(format!("/dev/snd/{name} (deleted)"), fds.join(fd)).unwrap();
            fs::remove_file(devices.join(name)).unwrap();
            fs::remove_file(class.join(name)).unwrap();
            set_pcm(name, "other/card0");
        }
        assert!(
            !check(1),
            "the old card number now belongs to another device"
        );
        assert!(!check(2), "the correct radio is still absent");
        set_pcm("pcmC4D0c", "radio/card4");
        assert!(!check(3), "only capture has returned");
        set_pcm("pcmC4D0p", "radio/card4");
        assert!(!check(4), "first observation with both endpoints");
        assert!(!check(4), "another check in the same interval");
        assert!(
            check(5),
            "both endpoints are back and the old handles remain"
        );
        fs::remove_dir_all(root).unwrap();
    }
}
