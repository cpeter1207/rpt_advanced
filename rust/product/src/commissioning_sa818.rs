//! Complete, explicitly authorized SA818 channel programming on a selected UART.

use rpt_advanced_core::runtime::RuntimeError;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, RawFd},
        unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const EXCHANGE_TIMEOUT: Duration = Duration::from_millis(1_200);

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Bandwidth {
    Narrow,
    Wide,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
/// A complete SA818 group together with its explicitly selected serial device.
pub struct Channel {
    pub(crate) device: String,
    pub(crate) rx_hz: u32,
    pub(crate) offset_hz: i32,
    pub(crate) bandwidth: Bandwidth,
    pub(crate) squelch: u8,
    pub(crate) tx_tone: String,
    pub(crate) rx_tone: String,
}

impl Channel {
    pub(crate) fn valid(&self) -> bool {
        self.validate().is_ok()
    }

    fn validate(&self) -> Result<(), RuntimeError> {
        let tx = self.tx_hz()?;
        let in_band = [134_000_000..=174_000_000, 400_000_000..=480_000_000]
            .iter()
            .any(|band| band.contains(&self.rx_hz) && band.contains(&tx));
        if !in_band
            || self.rx_hz % 100 != 0
            || tx % 100 != 0
            || self.squelch > 8
            || !valid_tone(&self.tx_tone)
            || !valid_tone(&self.rx_tone)
        {
            return Err(RuntimeError::Rejected);
        }
        Ok(())
    }

    fn tx_hz(&self) -> Result<u32, RuntimeError> {
        self.rx_hz
            .checked_add_signed(self.offset_hz)
            .ok_or(RuntimeError::Rejected)
    }

    fn command(&self) -> Result<String, RuntimeError> {
        self.validate()?;
        let mhz = |hz| format!("{}.{:04}", hz / 1_000_000, (hz % 1_000_000) / 100);
        let bandwidth = u8::from(self.bandwidth == Bandwidth::Wide);
        Ok(format!(
            "AT+DMOSETGROUP={bandwidth},{},{},{},{},{}\r\n",
            mhz(self.tx_hz()?),
            mhz(self.rx_hz),
            self.tx_tone,
            self.squelch,
            self.rx_tone
        ))
    }
}

fn valid_tone(value: &str) -> bool {
    match value.as_bytes() {
        [a, b, c, b'N' | b'I'] => [a, b, c].iter().all(|ch| matches!(ch, b'0'..=b'7')),
        [a, b, c, d] if [a, b, c, d].iter().all(|ch| ch.is_ascii_digit()) => value <= "0038",
        _ => false,
    }
}

fn numbered_tty(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|suffix| {
        !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
    })
}

fn serial_endpoint(candidate: &Path) -> Option<PathBuf> {
    let endpoint = candidate.canonicalize().ok()?;
    let name = endpoint.file_name()?.to_str()?;
    if endpoint.parent() != Some(Path::new("/dev"))
        || !["ttyUSB", "ttyACM", "ttyAMA", "ttyS"]
            .into_iter()
            .any(|prefix| numbered_tty(name, prefix))
        || !endpoint.metadata().ok()?.file_type().is_char_device()
    {
        return None;
    }
    let consoles = fs::read_to_string("/sys/class/tty/console/active").unwrap_or_default();
    (!consoles.split_whitespace().any(|console| console == name)).then_some(endpoint)
}

fn entries(path: &str) -> Vec<PathBuf> {
    let mut candidates: Vec<_> = fs::read_dir(path)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    candidates.sort_unstable();
    candidates
}

fn candidates() -> Vec<(String, PathBuf)> {
    let mut used = BTreeSet::new();
    entries("/dev/serial/by-id")
        .into_iter()
        .chain(entries("/dev/serial/by-path"))
        .chain([PathBuf::from("/dev/serial0")])
        .chain(entries("/dev").into_iter().filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| numbered_tty(name, "ttyUSB"))
        }))
        .filter_map(|path| {
            let name = path.to_str()?.to_owned();
            let endpoint = serial_endpoint(&path)?;
            used.insert(serial_identity(&name)?)
                .then_some((name, endpoint))
        })
        .collect()
}

pub(crate) fn devices() -> Vec<String> {
    candidates().into_iter().map(|(path, _)| path).collect()
}

pub(crate) fn program(channel: &Channel) -> Result<(), RuntimeError> {
    let command = channel.command()?;
    let (_, endpoint) = candidates()
        .into_iter()
        .find(|(path, _)| path == &channel.device)
        .ok_or(RuntimeError::Rejected)?;
    let expected = endpoint.metadata().map_err(|_| RuntimeError::Unavailable)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(&endpoint)
        .map_err(|error| match error.raw_os_error() {
            Some(libc::EBUSY) => RuntimeError::Busy,
            _ => RuntimeError::Unavailable,
        })?;
    let opened = file.metadata().map_err(|_| RuntimeError::Unavailable)?;
    if !opened.file_type().is_char_device()
        || (opened.dev(), opened.ino(), opened.rdev())
            != (expected.dev(), expected.ino(), expected.rdev())
        || serial_endpoint(Path::new(&channel.device)).as_ref() != Some(&endpoint)
    {
        return Err(RuntimeError::Unavailable);
    }
    program_group(file, &command)
}

pub(crate) fn serial_identity(path: &str) -> Option<u64> {
    let metadata = fs::metadata(path).ok()?;
    metadata
        .file_type()
        .is_char_device()
        .then_some(metadata.rdev())
}

fn program_group(file: File, command: &str) -> Result<(), RuntimeError> {
    let mut serial = Serial::claim(file)?;
    serial.exchange(b"AT+DMOCONNECT\r\n", b"+DMOCONNECT:", EXCHANGE_TIMEOUT)?;
    serial.exchange(command.as_bytes(), b"+DMOSETGROUP:", EXCHANGE_TIMEOUT)
}

struct Serial {
    file: File,
    original: libc::termios,
}

impl Serial {
    fn claim(file: File) -> Result<Self, RuntimeError> {
        let fd = file.as_raw_fd();
        // SAFETY: fd is owned by file, and the OS initializes the supplied termios record.
        let mut original = unsafe { std::mem::zeroed::<libc::termios>() };
        let mut exclusive: libc::c_int = 0;
        // SAFETY: The descriptor stays open and the pointed-to records are writable.
        unsafe {
            if libc::tcgetattr(fd, &mut original) != 0
                || libc::ioctl(fd, libc::TIOCGEXCL, &mut exclusive) != 0
            {
                return Err(RuntimeError::Unavailable);
            }
            if exclusive != 0 || libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) != 0 {
                return Err(RuntimeError::Busy);
            }
            if libc::ioctl(fd, libc::TIOCEXCL) != 0 {
                return Err(RuntimeError::Unavailable);
            }
        }
        let serial = Self { file, original };
        let mut settings = original;
        // SAFETY: settings is a copied termios record and serial retains the descriptor.
        unsafe {
            libc::cfmakeraw(&mut settings);
            settings.c_iflag &= !(libc::IXON | libc::IXOFF | libc::IXANY);
            settings.c_cflag &= !(libc::CRTSCTS | libc::CSTOPB | libc::PARENB);
            settings.c_cflag |= libc::CLOCAL | libc::CREAD;
            if libc::cfsetspeed(&mut settings, libc::B9600) != 0
                || libc::tcsetattr(fd, libc::TCSANOW, &settings) != 0
                || libc::tcflush(fd, libc::TCIFLUSH) != 0
            {
                return Err(RuntimeError::Unavailable);
            }
        }
        Ok(serial)
    }

    fn exchange(
        &mut self,
        command: &[u8],
        ack: &[u8],
        timeout: Duration,
    ) -> Result<(), RuntimeError> {
        let deadline = Instant::now() + timeout;
        let mut pending = command;
        while !pending.is_empty() {
            ready(self.file.as_raw_fd(), libc::POLLOUT, deadline)?;
            match self.file.write(pending) {
                Ok(0) => return Err(RuntimeError::Preparation),
                Ok(written) => pending = &pending[written..],
                Err(error) if retry(&error) => {}
                Err(_) => return Err(RuntimeError::Preparation),
            }
        }

        let mut response = [0; 256];
        let mut total = 0;
        let mut parsed = 0;
        while total < response.len() {
            ready(self.file.as_raw_fd(), libc::POLLIN, deadline)?;
            match self.file.read(&mut response[total..]) {
                Ok(0) => return Err(RuntimeError::Preparation),
                Ok(count) => total += count,
                Err(error) if retry(&error) => continue,
                Err(_) => return Err(RuntimeError::Preparation),
            }
            let bytes = &response[parsed..total];
            let complete = bytes
                .iter()
                .rposition(|&byte| byte == b'\n')
                .map_or(0, |index| index + 1);
            for line in bytes[..complete].split(|&byte| byte == b'\n') {
                if let Some(status) = line.strip_prefix(ack) {
                    return (status.trim_ascii() == b"0")
                        .then_some(())
                        .ok_or(RuntimeError::Preparation);
                }
            }
            parsed += complete;
        }
        Err(RuntimeError::Preparation)
    }
}

impl Drop for Serial {
    fn drop(&mut self) {
        let fd = self.file.as_raw_fd();
        // SAFETY: self still owns the claimed descriptor and its saved termios record.
        unsafe {
            libc::tcsetattr(fd, libc::TCSANOW, &self.original);
            libc::ioctl(fd, libc::TIOCNXCL);
        }
    }
}

fn retry(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
    )
}

fn ready(fd: RawFd, events: libc::c_short, deadline: Instant) -> Result<(), RuntimeError> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(RuntimeError::Preparation);
        }
        let mut poll = libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        // SAFETY: poll borrows one valid descriptor record during a bounded wait.
        let result =
            unsafe { libc::poll(&mut poll, 1, remaining.as_millis().max(1) as libc::c_int) };
        if result == 1 && poll.revents & events != 0 {
            return Ok(());
        }
        if result == 0
            || result < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
        {
            continue;
        }
        return Err(RuntimeError::Preparation);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel() -> Channel {
        Channel {
            device: "/dev/serial/by-id/fixture".into(),
            rx_hz: 446_125_000,
            offset_hz: -5_000_000,
            bandwidth: Bandwidth::Narrow,
            squelch: 4,
            tx_tone: "0000".into(),
            rx_tone: "023N".into(),
        }
    }

    #[test]
    fn complete_group_puts_transmit_before_receive_and_preserves_fields() {
        let mut channel = channel();
        assert_eq!(
            channel.command().unwrap(),
            "AT+DMOSETGROUP=0,441.1250,446.1250,0000,4,023N\r\n"
        );
        channel.offset_hz = 600_000;
        channel.bandwidth = Bandwidth::Wide;
        channel.rx_hz = 146_520_000;
        channel.tx_tone = "0038".into();
        assert_eq!(
            channel.command().unwrap(),
            "AT+DMOSETGROUP=1,147.1200,146.5200,0038,4,023N\r\n"
        );
    }

    #[test]
    fn rejects_cross_band_unrepresentable_and_malformed_groups() {
        let base = channel();
        for candidate in [
            Channel {
                offset_hz: -300_000_000,
                ..base.clone()
            },
            Channel {
                offset_hz: 1,
                ..base.clone()
            },
            Channel {
                rx_hz: 400_000_001,
                ..base.clone()
            },
            Channel {
                tx_tone: "0039".into(),
                ..base.clone()
            },
            Channel {
                rx_tone: "888N".into(),
                ..base.clone()
            },
            Channel {
                tx_tone: "0000\r\nAT+DMOCONNECT".into(),
                ..base.clone()
            },
            Channel { squelch: 9, ..base },
        ] {
            assert!(!candidate.valid());
        }
    }

    fn pseudo_terminal() -> (File, File) {
        use std::{os::fd::FromRawFd, ptr};
        let (mut master, mut slave) = (-1, -1);
        // SAFETY: openpty populates both descriptors; the optional inputs are unused.
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    ptr::null_mut(),
                    ptr::null(),
                    ptr::null(),
                )
            },
            0
        );
        // SAFETY: both descriptors are live and now owned by the returned files.
        unsafe {
            assert_eq!(libc::fcntl(slave, libc::F_SETFL, libc::O_NONBLOCK), 0);
            (File::from_raw_fd(master), File::from_raw_fd(slave))
        }
    }

    #[test]
    fn tty_programming_requires_handshake_and_sends_one_confirmed_group() {
        let (mut module, uart) = pseudo_terminal();
        let command = channel().command().unwrap();
        std::thread::scope(|scope| {
            let emulator = scope.spawn(|| {
                let connect = b"AT+DMOCONNECT\r\n";
                let mut received = [0; 15];
                module.read_exact(&mut received).unwrap();
                assert_eq!(&received, connect);
                module.write_all(b"\r\n+DMOCON").unwrap();
                module.write_all(b"NECT: 0\r\n").unwrap();
                let mut received = vec![0; command.len()];
                module.read_exact(&mut received).unwrap();
                assert_eq!(received, command.as_bytes());
                module.write_all(b"\r\n+DMOSETGROUP:0\r\n").unwrap();
            });
            program_group(uart, &command).unwrap();
            emulator.join().unwrap();
        });
    }

    #[test]
    fn tty_exchange_times_out_and_rejects_non_success_ack() {
        let (mut module, uart) = pseudo_terminal();
        let mut serial = Serial::claim(uart).unwrap();
        assert_eq!(
            serial.exchange(
                b"AT+DMOCONNECT\r\n",
                b"+DMOCONNECT:",
                Duration::from_millis(40)
            ),
            Err(RuntimeError::Preparation)
        );
        std::thread::scope(|scope| {
            let emulator = scope.spawn(|| {
                let mut received = [0; 30];
                module.read_exact(&mut received).unwrap();
                assert_eq!(&received[..15], b"AT+DMOCONNECT\r\n");
                assert_eq!(&received[15..], b"AT+DMOCONNECT\r\n");
                module.write_all(b"+DMOCONNECT:1\r\n").unwrap();
            });
            assert_eq!(
                serial.exchange(b"AT+DMOCONNECT\r\n", b"+DMOCONNECT:", EXCHANGE_TIMEOUT),
                Err(RuntimeError::Preparation)
            );
            emulator.join().unwrap();
        });
    }
}
