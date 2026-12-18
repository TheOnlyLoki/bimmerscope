//! Detects USB serial adapters (K+DCAN cables are FTDI FT232R) via sysfs.
//! Linux only for now.

use std::fs;
use std::path::{Path, PathBuf};

const SYSFS_USB_SERIAL: &str = "/sys/bus/usb-serial/devices";

/// Can we open the tty? Probes with `O_NONBLOCK` so it does not wait for carrier.
/// Only a permission error counts: a port that our own diagnosis holds open
/// (exclusive, `EBUSY`) is still accessible.
fn can_open(dev: &Path) -> bool {
    !matches!(open_probe(dev), Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied)
}

#[cfg(unix)]
fn open_probe(dev: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    /// `O_NONBLOCK` on Linux.
    const O_NONBLOCK: i32 = 0o4000;
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(O_NONBLOCK)
        .open(dev)
}

#[cfg(not(unix))]
fn open_probe(dev: &Path) -> std::io::Result<fs::File> {
    fs::OpenOptions::new().read(true).write(true).open(dev)
}

#[derive(Debug, Clone)]
pub struct Port {
    pub dev: PathBuf,
    pub driver: String,
    pub vid_pid: String,
    pub product: String,
    pub serial: String,
    pub latency_ms: Option<u32>,
    pub accessible: bool,
}

impl Port {
    pub fn is_ftdi(&self) -> bool {
        self.driver == "ftdi_sio"
    }
}

pub fn scan() -> Vec<Port> {
    scan_in(Path::new(SYSFS_USB_SERIAL), Path::new("/dev"))
}

/// `scan` with the sysfs class directory and the device directory as
/// parameters, so tests can use a fake tree.
fn scan_in(sysfs_root: &Path, dev_root: &Path) -> Vec<Port> {
    let Ok(entries) = fs::read_dir(sysfs_root) else {
        return Vec::new();
    };
    let mut ports: Vec<Port> = entries
        .flatten()
        .filter_map(|e| port(&e.path(), dev_root))
        .collect();
    ports.sort_by(|a, b| a.dev.cmp(&b.dev));
    ports
}

/// The cable of `--demo`: made up, so the real USB devices (and their serial
/// numbers) are never read or shown.
pub fn demo_ports() -> Vec<Port> {
    vec![Port {
        dev: PathBuf::from("/dev/ttyUSB0"),
        driver: "ftdi_sio".into(),
        vid_pid: "0403:6001".into(),
        product: "K+DCAN demo cable (simulated)".into(),
        serial: "DEMO0001".into(),
        latency_ms: Some(1),
        accessible: true,
    }]
}

fn port(sys: &Path, dev_root: &Path) -> Option<Port> {
    let name = sys.file_name()?.to_str()?.to_string();
    let real = fs::canonicalize(sys).ok()?;
    // .../<usb-device>/<interface>/ttyUSBn
    let usb = real.parent()?.parent()?;
    let read = |p: &Path| {
        fs::read_to_string(p)
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    let driver = fs::read_link(sys.join("driver"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();
    let dev = dev_root.join(&name);
    let accessible = can_open(&dev);
    Some(Port {
        latency_ms: read(&sys.join("latency_timer")).parse().ok(),
        vid_pid: format!(
            "{}:{}",
            read(&usb.join("idVendor")),
            read(&usb.join("idProduct"))
        ),
        product: read(&usb.join("product")),
        serial: read(&usb.join("serial")),
        driver,
        dev,
        accessible,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    /// Fake `/sys/bus/usb-serial/devices` and `/dev` in a tempdir.
    struct Fixture {
        _tmp: tempfile::TempDir,
        sysfs: PathBuf,
        dev: PathBuf,
        devices: PathBuf,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let sysfs = tmp.path().join("sys/bus/usb-serial/devices");
        let dev = tmp.path().join("dev");
        let devices = tmp.path().join("devices");
        fs::create_dir_all(&sysfs).unwrap();
        fs::create_dir_all(&dev).unwrap();
        Fixture {
            _tmp: tmp,
            sysfs,
            dev,
            devices,
        }
    }

    /// Adds a tty like the kernel does: the real directory is
    /// `devices/<usb>/1-1:1.0/<name>`, the class entry links to it.
    /// `usb_files` go to the USB device directory, `tty_files` to the tty.
    fn add_tty(
        fx: &Fixture,
        name: &str,
        usb: &str,
        usb_files: &[(&str, &str)],
        tty_files: &[(&str, &str)],
        driver: Option<&str>,
    ) {
        let usb_dir = fx.devices.join(usb);
        let real = usb_dir.join("1-1:1.0").join(name);
        fs::create_dir_all(&real).unwrap();
        for (file, body) in usb_files {
            fs::write(usb_dir.join(file), body).unwrap();
        }
        for (file, body) in tty_files {
            fs::write(real.join(file), body).unwrap();
        }
        if let Some(d) = driver {
            let target = format!("/sys/bus/usb-serial/drivers/{d}");
            symlink(target, real.join("driver")).unwrap();
        }
        symlink(&real, fx.sysfs.join(name)).unwrap();
    }

    /// An FTDI FT232R cable at `usb1/1-1`.
    fn ftdi(fx: &Fixture, name: &str, tty_files: &[(&str, &str)]) {
        add_tty(
            fx,
            name,
            "usb1/1-1",
            &[
                ("idVendor", "0403\n"),
                ("idProduct", "6001\n"),
                ("product", "FT232R USB UART\n"),
                ("serial", "A50285BI\n"),
            ],
            tty_files,
            Some("ftdi_sio"),
        );
    }

    /// Effective uid 0 can read and write anything, so permission
    /// tests skip.
    fn is_root() -> bool {
        let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
        status
            .lines()
            .find_map(|l| l.strip_prefix("Uid:"))
            .and_then(|uid| uid.split_whitespace().next())
            .is_some_and(|euid| euid == "0")
    }

    #[test]
    fn reads_ftdi_port_fields() {
        let fx = fixture();
        ftdi(&fx, "ttyUSB0", &[("latency_timer", "1\n")]);
        let ports = scan_in(&fx.sysfs, &fx.dev);
        assert_eq!(ports.len(), 1);
        let p = &ports[0];
        assert_eq!(p.dev, fx.dev.join("ttyUSB0"));
        assert_eq!(p.driver, "ftdi_sio");
        assert_eq!(p.vid_pid, "0403:6001");
        assert_eq!(p.product, "FT232R USB UART");
        assert_eq!(p.serial, "A50285BI");
        assert_eq!(p.latency_ms, Some(1));
        assert!(p.is_ftdi());
    }

    #[test]
    fn non_ftdi_port_is_not_ftdi() {
        let fx = fixture();
        ftdi(&fx, "ttyUSB0", &[("latency_timer", "1\n")]);
        add_tty(
            &fx,
            "ttyUSB1",
            "usb1/1-2",
            &[
                ("idVendor", "10c4\n"),
                ("idProduct", "ea60\n"),
                ("product", "CP2102\n"),
            ],
            &[("latency_timer", "16\n")],
            Some("cp210x"),
        );
        let ports = scan_in(&fx.sysfs, &fx.dev);
        assert_eq!(ports.len(), 2);
        // Sorted by device path.
        assert_eq!(ports[0].dev, fx.dev.join("ttyUSB0"));
        let other = &ports[1];
        assert_eq!(other.dev, fx.dev.join("ttyUSB1"));
        assert_eq!(other.driver, "cp210x");
        assert_eq!(other.vid_pid, "10c4:ea60");
        assert_eq!(other.product, "CP2102");
        assert_eq!(other.serial, "", "missing serial file gives empty string");
        assert_eq!(other.latency_ms, Some(16));
        assert!(!other.is_ftdi());
    }

    #[test]
    fn missing_and_garbage_files_give_defaults() {
        let fx = fixture();
        // No driver link, no usb attributes, latency not a number.
        add_tty(
            &fx,
            "ttyUSB0",
            "usb1/1-1",
            &[],
            &[("latency_timer", "fast\n")],
            None,
        );
        let ports = scan_in(&fx.sysfs, &fx.dev);
        assert_eq!(ports.len(), 1);
        let p = &ports[0];
        assert_eq!(p.driver, "");
        assert_eq!(p.vid_pid, ":");
        assert_eq!(p.product, "");
        assert_eq!(p.serial, "");
        assert_eq!(p.latency_ms, None);
        assert!(!p.is_ftdi());
    }

    #[test]
    fn unreadable_latency_timer_is_none() {
        if is_root() {
            eprintln!("skip: root reads a chmod 000 file");
            return;
        }
        let fx = fixture();
        add_tty(
            &fx,
            "ttyUSB0",
            "usb1/1-1",
            &[],
            &[("latency_timer", "1\n")],
            None,
        );
        let lat = fx.devices.join("usb1/1-1/1-1:1.0/ttyUSB0/latency_timer");
        fs::set_permissions(&lat, fs::Permissions::from_mode(0o000)).unwrap();
        let ports = scan_in(&fx.sysfs, &fx.dev);
        assert_eq!(ports[0].latency_ms, None);
    }

    #[test]
    fn dangling_entry_is_skipped() {
        let fx = fixture();
        symlink(fx.devices.join("gone"), fx.sysfs.join("ttyUSB9")).unwrap();
        ftdi(&fx, "ttyUSB0", &[]);
        let ports = scan_in(&fx.sysfs, &fx.dev);
        assert_eq!(ports.len(), 1);
        assert_eq!(ports[0].dev, fx.dev.join("ttyUSB0"));
    }

    #[test]
    fn missing_sysfs_root_gives_no_ports() {
        let fx = fixture();
        let absent = fx.sysfs.join("does-not-exist");
        assert!(scan_in(&absent, &fx.dev).is_empty());
    }

    #[test]
    fn accessible_for_existing_and_missing_dev() {
        let fx = fixture();
        fs::write(fx.dev.join("ttyUSB0"), "").unwrap();
        ftdi(&fx, "ttyUSB0", &[]);
        let ports = scan_in(&fx.sysfs, &fx.dev);
        assert!(ports[0].accessible, "existing node");
        // Missing node is not a permission problem.
        assert!(can_open(&fx.dev.join("ttyUSB7")), "missing node");
    }

    #[test]
    fn unopenable_dev_is_not_accessible() {
        if is_root() {
            eprintln!("skip: root can open a chmod 000 file");
            return;
        }
        let fx = fixture();
        let node = fx.dev.join("ttyUSB0");
        fs::write(&node, "").unwrap();
        fs::set_permissions(&node, fs::Permissions::from_mode(0o000)).unwrap();
        ftdi(&fx, "ttyUSB0", &[]);
        let ports = scan_in(&fx.sysfs, &fx.dev);
        assert!(!ports[0].accessible);
        assert!(!can_open(&node));
    }

    #[test]
    fn scan_on_this_machine_does_not_panic() {
        // Whatever is plugged in; only checks that the real path runs.
        let _ = scan();
    }
}

#[cfg(test)]
mod demo_tests {
    use super::*;

    #[test]
    fn demo_cable_is_made_up_and_ready() {
        let ports = demo_ports();
        assert_eq!(ports.len(), 1);
        let p = &ports[0];
        assert!(p.is_ftdi() && p.accessible);
        assert_eq!(p.latency_ms, Some(1));
        assert!(p.serial.starts_with("DEMO"));
        assert!(p.product.contains("simulated"));
    }
}
