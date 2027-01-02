//! Serial ports through termios, each by its device that waits for no
//! carrier (`/dev/cu.*`).

use std::fs::File;
use std::os::fd::AsRawFd;

use rustnative_core::ServiceError;
use rustnative_core::industrial::{SerialPort, SerialService, SerialSettings};

/// Serial ports.
#[derive(Debug, Default, Clone, Copy)]
pub struct MacosSerial;

struct Port(File);

impl SerialPort for Port {
    fn write(&mut self, bytes: &[u8]) -> Result<usize, ServiceError> {
        std::io::Write::write(&mut self.0, bytes).map_err(ServiceError::from_error)
    }

    fn read(&mut self, buffer: &mut [u8]) -> Result<usize, ServiceError> {
        std::io::Read::read(&mut self.0, buffer).map_err(ServiceError::from_error)
    }
}

/// The fastest that termios itself knows; a driver is asked for more.
const FASTEST: u32 = 230_400;

fn failed(what: &str) -> ServiceError {
    let error = std::io::Error::last_os_error();
    ServiceError::new(format!("{what}: {error}")).with_source(error)
}

/// Has `options` frame each byte as `settings` say.
fn frame(options: &mut libc::termios, settings: SerialSettings) {
    options.c_cflag &= !(libc::CSIZE | libc::CSTOPB | libc::PARENB | libc::PARODD);
    options.c_cflag |= libc::CLOCAL
        | libc::CREAD
        | match settings.data_bits {
            5 => libc::CS5,
            6 => libc::CS6,
            7 => libc::CS7,
            _ => libc::CS8,
        };
    if settings.two_stop_bits {
        options.c_cflag |= libc::CSTOPB;
    }
    if settings.even_parity {
        options.c_cflag |= libc::PARENB;
    }
}

/// Raw mode with `settings`, reads waiting up to half a second (as on the
/// other systems).
fn configure(file: &File, settings: SerialSettings) -> Result<(), ServiceError> {
    /// `IOSSIOSPEED`, of `IOKit`'s `serial/ioss.h`: the speed in bits a second,
    /// whichever it is.
    const SPEED: libc::c_ulong = 0x8008_5402;
    let port = file.as_raw_fd();
    let speed = libc::speed_t::from(settings.baud);
    let known = settings.baud <= FASTEST;
    // SAFETY: plain data, for which zeroes are valid, and an open descriptor
    // from which `tcgetattr` fills it.
    let current = unsafe {
        let mut options: libc::termios = std::mem::zeroed();
        (libc::tcgetattr(port, &raw mut options) == 0).then_some(options)
    };
    let mut options = current.ok_or_else(|| failed("not a serial port"))?;
    // SAFETY: the structure that `tcgetattr` filled.
    let taken = unsafe {
        libc::cfmakeraw(&raw mut options);
        libc::cfsetspeed(&raw mut options, if known { speed } else { libc::B9600 }) == 0
    };
    if !taken {
        return Err(failed("set the speed"));
    }
    frame(&mut options, settings);
    // A read returns what has arrived, or nothing after 0.5 s.
    options.c_cc[libc::VMIN] = 0;
    options.c_cc[libc::VTIME] = 5;
    // SAFETY: an open descriptor and a complete termios.
    if unsafe { libc::tcsetattr(port, libc::TCSANOW, &raw const options) } != 0 {
        return Err(failed("configure the port"));
    }
    // SAFETY: an open descriptor, and a speed that is read.
    if !known && unsafe { libc::ioctl(port, SPEED, &raw const speed) } != 0 {
        return Err(failed(&format!("the port does not take {} baud", settings.baud)));
    }
    Ok(())
}

impl SerialService for MacosSerial {
    fn ports(&self) -> Result<Vec<String>, ServiceError> {
        let devices = std::fs::read_dir("/dev")
            .map_err(|error| ServiceError::new(format!("list /dev: {error}")).with_source(error))?;
        let mut ports: Vec<String> = devices
            .flatten()
            .filter_map(|device| device.file_name().into_string().ok())
            .filter(|name| name.starts_with("cu."))
            .map(|name| format!("/dev/{name}"))
            .collect();
        ports.sort();
        Ok(ports)
    }

    fn open(
        &self,
        port: &str,
        settings: SerialSettings,
    ) -> Result<Box<dyn SerialPort>, ServiceError> {
        use std::os::unix::fs::OpenOptionsExt as _;
        // A bare name (`cu.usbserial-1`) is under `/dev`.
        let path = if port.starts_with('/') { port.to_owned() } else { format!("/dev/{port}") };
        // Without `O_NONBLOCK` opening a `/dev/tty.*` waits for a carrier.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(&path)
            .map_err(|failure| {
                ServiceError::new(format!("open {path}: {failure}")).with_source(failure)
            })?;
        let held = file.as_raw_fd();
        // SAFETY: an open descriptor. The port is this application's alone
        // until it is closed, and its reads and writes wait again.
        let ready = unsafe {
            libc::ioctl(held, libc::c_ulong::from(libc::TIOCEXCL.cast_unsigned())) == 0
                && libc::fcntl(held, libc::F_SETFL, 0) != -1
        };
        if !ready {
            return Err(failed(&format!("{path} is not a serial port")));
        }
        configure(&file, settings)?;
        Ok(Box::new(Port(file)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_serial_port_is_configured_raw_and_carries_bytes_both_ways() {
        // A pseudo-terminal stands in for the device.
        // SAFETY: plain calls on the descriptor that `posix_openpt` returns.
        let (mut leader, follower): (File, String) = unsafe {
            let leader = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
            assert!(leader >= 0 && libc::grantpt(leader) == 0 && libc::unlockpt(leader) == 0);
            let name =
                std::ffi::CStr::from_ptr(libc::ptsname(leader)).to_string_lossy().into_owned();
            (std::os::fd::FromRawFd::from_raw_fd(leader), name)
        };
        let open = |baud| {
            MacosSerial.open(&follower, SerialSettings { baud, ..SerialSettings::default() })
        };
        let mut port = open(115_200).expect("opens");
        port.write(b"ping").expect("writes");
        let mut buffer = [0_u8; 16];
        let read = std::io::Read::read(&mut leader, &mut buffer).expect("the device reads");
        assert_eq!(&buffer[..read], b"ping", "raw: no echo or translation");
        std::io::Write::write_all(&mut leader, b"pong\n").expect("the device writes");
        let read = port.read(&mut buffer).expect("reads");
        assert_eq!(&buffer[..read], b"pong\n", "raw: no line discipline");
        let started = std::time::Instant::now();
        assert_eq!(port.read(&mut buffer).expect("an empty read"), 0, "nothing arrived");
        assert!(started.elapsed() >= std::time::Duration::from_millis(400), "it waited");
        // (That it is refused to a second opener shows on a real port alone: the
        // kernel holds a pseudo-terminal to that only for the administrator.)
        drop(port);
        // No driver is behind it that could take a speed of its own.
        let refused = open(921_600).err().expect("no such speed");
        assert!(refused.to_string().contains("921600 baud"), "{refused}");
        let ports = MacosSerial.ports().expect("listed");
        assert!(ports.iter().all(|port| port.starts_with("/dev/cu.")), "{ports:?}");
    }

    // (A pseudo-terminal keeps to eight bits, whatever it is told.)
    #[test]
    fn a_byte_is_framed_as_the_settings_say() {
        // SAFETY: plain data, for which zeroes are valid.
        let mut options: libc::termios = unsafe { std::mem::zeroed() };
        let all = libc::CSIZE | libc::CSTOPB | libc::PARENB | libc::PARODD;
        let mut framed = |data_bits, two_stop_bits, even_parity| {
            // What the one before left is no part of it.
            options.c_cflag |= all;
            let settings = SerialSettings {
                data_bits,
                two_stop_bits,
                even_parity,
                ..SerialSettings::default()
            };
            frame(&mut options, settings);
            assert!(options.c_cflag & libc::CREAD != 0 && options.c_cflag & libc::CLOCAL != 0);
            options.c_cflag & all
        };
        assert_eq!(framed(8, false, false), libc::CS8);
        assert_eq!(framed(7, false, true), libc::CS7 | libc::PARENB);
        assert_eq!(framed(6, true, false), libc::CS6 | libc::CSTOPB);
        assert_eq!(framed(5, true, true), libc::CS5 | libc::CSTOPB | libc::PARENB);
    }

    #[test]
    fn what_is_no_serial_port_is_refused() {
        for path in ["/dev/null", "no-such-port"] {
            assert!(MacosSerial.open(path, SerialSettings::default()).is_err(), "{path}");
        }
    }
}
