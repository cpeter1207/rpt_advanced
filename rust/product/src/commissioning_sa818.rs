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
    pub(crate) fn monitor(&self) -> Self {
        Self {
            squelch: 0,
            ..self.clone()
        }
    }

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

fn onboard_uart(model: &[u8]) -> &'static str {
    // Pi 5 uses serial0 for its separate debug connector. A GPIO HAT uses
    // UART0 on the 40-pin header when that UART is enabled by the OS.
    if model.starts_with(b"Raspberry Pi 5 Model ") {
        "/dev/ttyAMA0"
    } else {
        "/dev/serial0"
    }
}

fn candidates() -> Vec<(String, PathBuf)> {
    let mut used = BTreeSet::new();
    let model = fs::read("/proc/device-tree/model").unwrap_or_default();
    entries("/dev/serial/by-id")
        .into_iter()
        .chain(entries("/dev/serial/by-path"))
        .chain([PathBuf::from(onboard_uart(&model))])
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
    program_explicit(open(&channel.device)?, &command)
}

pub(crate) fn retune(channel: &Channel) -> Result<(), RuntimeError> {
    let command = channel.command()?;
    program_group(open(&channel.device)?, &command)
}

pub(crate) fn read(device: &str) -> Result<Channel, RuntimeError> {
    read_group(open(device)?, device)
}

fn open(device: &str) -> Result<File, RuntimeError> {
    let (_, endpoint) = candidates()
        .into_iter()
        .find(|(path, _)| path == device)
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
        || serial_endpoint(Path::new(device)).as_ref() != Some(&endpoint)
    {
        return Err(RuntimeError::Unavailable);
    }
    Ok(file)
}

pub(crate) fn serial_identity(path: &str) -> Option<u64> {
    let metadata = fs::metadata(path).ok()?;
    metadata
        .file_type()
        .is_char_device()
        .then_some(metadata.rdev())
}

fn program_group(file: File, command: &str) -> Result<(), RuntimeError> {
    let mut serial = Serial::connect(file)?;
    serial.exchange(command.as_bytes(), b"+DMOSETGROUP:", EXCHANGE_TIMEOUT)
}

fn program_explicit(file: File, command: &str) -> Result<(), RuntimeError> {
    let mut serial = Serial::connect(file)?;
    serial.exchange(command.as_bytes(), b"+DMOSETGROUP:", EXCHANGE_TIMEOUT)?;
    // All three switches use the module's active-low convention.
    serial.exchange(
        b"AT+SETFILTER=1,1,1\r\n",
        b"+DMOSETFILTER:",
        EXCHANGE_TIMEOUT,
    )
}

const READ_GROUP_PREFIX: &[u8] = b"+DMOREADGROUP";

fn read_group(file: File, device: &str) -> Result<Channel, RuntimeError> {
    let mut serial = Serial::connect(file)?;
    serial.reply(b"AT+DMOREADGROUP\r\n", EXCHANGE_TIMEOUT, |line| {
        line.starts_with(READ_GROUP_PREFIX)
            .then(|| parse_read_group(device, line).ok_or(RuntimeError::Preparation))
    })
}

fn parse_read_group(device: &str, response: &[u8]) -> Option<Channel> {
    let (separator, group) = response.strip_prefix(READ_GROUP_PREFIX)?.split_first()?;
    if !matches!(separator, b':' | b'=') {
        return None;
    }
    let fields = std::str::from_utf8(group)
        .ok()?
        .split(',')
        .map(str::trim)
        .collect::<Vec<_>>();
    let [bandwidth, transmit, receive, tx_tone, squelch, rx_tone] = fields.as_slice() else {
        return None;
    };
    let hertz = |frequency: &str| {
        let (mhz, steps) = frequency.split_once('.')?;
        if mhz.len() != 3
            || steps.len() != 4
            || ![mhz, steps]
                .into_iter()
                .all(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
        {
            return None;
        }
        Some(mhz.parse::<u32>().ok()? * 1_000_000 + steps.parse::<u32>().ok()? * 100)
    };
    let rx_hz = hertz(receive)?;
    let tx_hz = hertz(transmit)?;
    let channel = Channel {
        device: device.to_owned(),
        rx_hz,
        offset_hz: i32::try_from(i64::from(tx_hz) - i64::from(rx_hz)).ok()?,
        bandwidth: match *bandwidth {
            "0" => Bandwidth::Narrow,
            "1" => Bandwidth::Wide,
            _ => return None,
        },
        squelch: squelch.parse::<u8>().ok()?,
        tx_tone: (*tx_tone).to_owned(),
        rx_tone: (*rx_tone).to_owned(),
    };
    channel.valid().then_some(channel)
}

struct Serial {
    file: File,
    original: libc::termios,
}

impl Serial {
    fn connect(file: File) -> Result<Self, RuntimeError> {
        let mut serial = Self::claim(file)?;
        serial.exchange(b"AT+DMOCONNECT\r\n", b"+DMOCONNECT:", EXCHANGE_TIMEOUT)?;
        Ok(serial)
    }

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
        self.reply(command, timeout, |line| {
            line.strip_prefix(ack).map(|status| {
                (status.trim_ascii() == b"0")
                    .then_some(())
                    .ok_or(RuntimeError::Preparation)
            })
        })
    }

    fn reply<T>(
        &mut self,
        command: &[u8],
        timeout: Duration,
        mut parse: impl FnMut(&[u8]) -> Option<Result<T, RuntimeError>>,
    ) -> Result<T, RuntimeError> {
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
                if let Some(reply) = parse(line.trim_ascii()) {
                    return reply;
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
    fn commissioning_monitor_changes_only_the_hardware_squelch_setting() {
        let saved = channel();
        assert_eq!(
            saved.monitor().command().unwrap(),
            "AT+DMOSETGROUP=0,441.1250,446.1250,0000,0,023N\r\n"
        );
        assert_eq!(saved.squelch, 4);
    }

    #[test]
    fn commissioning_sa818_uses_the_pi5_gpio_header_uart() {
        assert_eq!(
            onboard_uart(b"Raspberry Pi 5 Model B Rev 1.0\0"),
            "/dev/ttyAMA0"
        );
        assert_eq!(
            onboard_uart(b"Raspberry Pi 4 Model B Rev 1.5\0"),
            "/dev/serial0"
        );
        assert_eq!(onboard_uart(b""), "/dev/serial0");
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
    fn discovery_excludes_nonserial_paths_and_unlisted_terminal_aliases() {
        let (_module, uart) = pseudo_terminal();
        let alias = format!("/proc/self/fd/{}", uart.as_raw_fd());
        assert_eq!(
            serial_identity(&alias),
            Some(uart.metadata().unwrap().rdev())
        );
        assert_eq!(serial_identity("."), None);
        assert!(serial_endpoint(Path::new(&alias)).is_none());
        assert_eq!(read(&alias), Err(RuntimeError::Rejected));
        let settings = Channel {
            device: alias,
            ..channel()
        };
        assert_eq!(program(&settings), Err(RuntimeError::Rejected));
        assert_eq!(retune(&settings), Err(RuntimeError::Rejected));

        for name in ["ttyUSB", "ttyUSBfallback", "ttyACM0", "ttyUSB0.old"] {
            assert!(!numbered_tty(name, "ttyUSB"), "accepted {name}");
        }
        for name in ["ttyUSB0", "ttyUSB45"] {
            assert!(numbered_tty(name, "ttyUSB"), "rejected {name}");
        }
    }

    #[test]
    fn tty_claim_is_exclusive_until_the_owner_releases_it() {
        let (_module, uart) = pseudo_terminal();
        let alias = format!("/proc/self/fd/{}", uart.as_raw_fd());
        let second_open = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&alias)
            .unwrap();
        let owner = Serial::claim(uart).unwrap();
        assert!(matches!(
            Serial::claim(second_open.try_clone().unwrap()),
            Err(RuntimeError::Busy)
        ));
        drop(owner);
        assert!(Serial::claim(second_open).is_ok());
        assert!(matches!(
            Serial::claim(File::open(".").unwrap()),
            Err(RuntimeError::Unavailable)
        ));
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

    #[test]
    fn tty_read_group_rejects_an_overlong_unterminated_reply() {
        let (mut module, uart) = pseudo_terminal();
        std::thread::scope(|scope| {
            let emulator = scope.spawn(|| {
                expect_serial(&mut module, b"AT+DMOCONNECT\r\n", b"+DMOCONNECT:0\r\n");
                expect_serial(&mut module, b"AT+DMOREADGROUP\r\n", &[b'x'; 256]);
            });
            assert_eq!(
                read_group(uart, &channel().device),
                Err(RuntimeError::Preparation)
            );
            emulator.join().unwrap();
        });
    }

    #[test]
    fn read_group_requires_a_complete_valid_radio_reply() {
        let device = &channel().device;
        let expected = channel();
        for separator in [b':', b'='] {
            let reply = format!(
                "+DMOREADGROUP{}0,441.1250,446.1250,0000,4,023N\r",
                char::from(separator)
            );
            assert_eq!(
                parse_read_group(device, reply.as_bytes()),
                Some(expected.clone())
            );
        }
        for reply in [
            "+DMOREADGROUP:0",
            "+DMOREADGROUP:0,441.1250,446.1250,0000,4",
            "+DMOREADGROUP:0,145.1250,446.1250,0000,4,023N",
            "+DMOREADGROUP=0,441.125,446.1250,0000,4,023N",
            "+DMOREADGROUP=0,441.1250,446.1250,0000,4,023N,extra",
            "+DMOREADGROUP=2,441.1250,446.1250,0000,4,023N",
            "+DMOREADGROUP=0,441.1250,446.1250,0000,unknown,023N",
            "+DMOSETGROUP=0,441.1250,446.1250,0000,4,023N",
        ] {
            assert!(parse_read_group(device, reply.as_bytes()).is_none());
        }
        assert!(parse_read_group(device, b"+DMOREADGROUP=0,\xff").is_none());
    }

    #[test]
    fn tty_read_programmed_group_queries_only_and_never_sets_frequency() {
        let (mut module, uart) = pseudo_terminal();
        std::thread::scope(|scope| {
            let emulator = scope.spawn(|| {
                expect_serial(&mut module, b"AT+DMOCONNECT\r\n", b"+DMOCONNECT:0\r\n");
                expect_serial(
                    &mut module,
                    b"AT+DMOREADGROUP\r\n",
                    b"\r\n+DMOREADGROUP=0,441.1250,446.1250,0000,4,023N\r\n",
                );
            });
            assert_eq!(read_group(uart, &channel().device), Ok(channel()));
            emulator.join().unwrap();
        });
    }

    #[test]
    fn explicit_tty_programming_requires_filter_ack_after_group_ack() {
        let (mut module, uart) = pseudo_terminal();
        let command = channel().command().unwrap();
        std::thread::scope(|scope| {
            let emulator = scope.spawn(|| {
                expect_serial(&mut module, b"AT+DMOCONNECT\r\n", b"+DMOCONNECT:0\r\n");
                expect_serial(&mut module, command.as_bytes(), b"+DMOSETGROUP:0\r\n");
                expect_serial(
                    &mut module,
                    b"AT+SETFILTER=1,1,1\r\n",
                    b"+DMOSETFILTER:1\r\n",
                );
            });
            assert_eq!(
                program_explicit(uart, &command),
                Err(RuntimeError::Preparation)
            );
            emulator.join().unwrap();
        });
    }

    fn expect_serial(module: &mut File, command: &[u8], response: &[u8]) {
        let mut received = vec![0; command.len()];
        module.read_exact(&mut received).unwrap();
        assert_eq!(received, command);
        module.write_all(response).unwrap();
    }
}
