use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

pub const ANY: &str = "gpu";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vendor {
    Nvidia,
    Amd,
    Intel,
    Apple,
    Other,
}

impl Vendor {
    fn of_pci(id: u16) -> Vendor {
        match id {
            0x10de => Vendor::Nvidia,
            0x1002 => Vendor::Amd,
            0x8086 => Vendor::Intel,
            0x106b => Vendor::Apple,
            _ => Vendor::Other,
        }
    }

    fn of_text(text: &str) -> Vendor {
        let t = text.to_ascii_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| t.contains(w));
        if has(&["nvidia", "geforce", "nvaccelerator"]) {
            Vendor::Nvidia
        } else if has(&["amd", "radeon"]) {
            Vendor::Amd
        } else if has(&["intel"]) {
            Vendor::Intel
        } else if has(&["apple", "agx"]) {
            Vendor::Apple
        } else {
            Vendor::Other
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Vendor::Nvidia => "NVIDIA",
            Vendor::Amd => "AMD",
            Vendor::Intel => "Intel",
            Vendor::Apple => "Apple",
            Vendor::Other => "other",
        }
    }

    pub fn cap(self) -> Option<&'static str> {
        match self {
            Vendor::Nvidia => Some("gpu:nvidia"),
            Vendor::Amd => Some("gpu:amd"),
            Vendor::Intel => Some("gpu:intel"),
            Vendor::Apple => Some("gpu:apple"),
            Vendor::Other => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gpu {
    pub vendor: Vendor,
    pub name: String,
    pub driver: bool,
}

impl Gpu {
    fn new(vendor: Vendor, name: String) -> Gpu {
        Gpu { vendor, name, driver: true }
    }
}

pub fn caps(gpus: &[Gpu]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if !gpus.is_empty() {
        out.push(ANY.to_string());
    }
    for cap in gpus.iter().filter(|g| g.driver).filter_map(|g| g.vendor.cap()) {
        if !out.iter().any(|c| c == cap) {
            out.push(cap.to_string());
        }
    }
    out
}

pub fn names(gpus: &[Gpu]) -> Vec<String> {
    gpus.iter()
        .map(|g| {
            let named = g.vendor == Vendor::Other || g.name.to_ascii_lowercase().contains(&g.vendor.label().to_ascii_lowercase());
            let name = if named { g.name.clone() } else { format!("{} {}", g.vendor.label(), g.name) };
            if g.driver { name } else { format!("{name} (no vendor driver)") }
        })
        .collect()
}

fn entries(dir: &Path) -> Vec<std::fs::DirEntry> {
    let mut out: Vec<_> = std::fs::read_dir(dir).map(|d| d.flatten().collect()).unwrap_or_default();
    out.sort_by_key(std::fs::DirEntry::file_name);
    out
}

fn line_after<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    text.lines().find_map(|l| l.strip_prefix(prefix)).map(str::trim)
}

fn hex(path: &Path) -> Option<u16> {
    let raw = std::fs::read_to_string(path).ok()?;
    u16::from_str_radix(raw.trim().trim_start_matches("0x"), 16).ok()
}

pub fn linux(root: &Path) -> Vec<Gpu> {
    let mut out: Vec<Gpu> = Vec::new();
    let mut slots: Vec<String> = Vec::new();
    for e in entries(&root.join("proc/driver/nvidia/gpus")) {
        let slot = e.file_name().to_string_lossy().into_owned();
        let info = std::fs::read_to_string(e.path().join("information")).unwrap_or_default();
        let model = line_after(&info, "Model:").map_or_else(|| slot.clone(), str::to_string);
        out.push(Gpu::new(Vendor::Nvidia, model));
        slots.push(slot.to_ascii_lowercase());
    }
    for e in entries(&root.join("dev/dri")) {
        let node = e.file_name().to_string_lossy().into_owned();
        if !node.starts_with("renderD") {
            continue;
        }
        let device = root.join("sys/class/drm").join(&node).join("device");
        let uevent = std::fs::read_to_string(device.join("uevent")).unwrap_or_default();
        if line_after(&uevent, "PCI_SLOT_NAME=").is_some_and(|s| slots.contains(&s.to_ascii_lowercase())) {
            continue;
        }
        let vendor_id = hex(&device.join("vendor"));
        let vendor = vendor_id.map_or(Vendor::Other, Vendor::of_pci);
        let name = match (vendor_id, hex(&device.join("device"))) {
            (Some(v), Some(d)) => format!("GPU {v:04x}:{d:04x}"),
            _ => format!("GPU {}", line_after(&uevent, "DRIVER=").unwrap_or(&node)),
        };
        out.push(Gpu { vendor, name, driver: vendor != Vendor::Nvidia });
    }
    out
}

pub fn ioreg(text: &str) -> Vec<Gpu> {
    text.split("+-o ")
        .skip(1)
        .filter_map(|block| {
            let class = block.lines().next().unwrap_or_default();
            let model = block.lines().find_map(|l| l.split_once("\"model\" = ")).map(|(_, v)| v.trim().trim_matches(['<', '>', '"']).to_string());
            let name = model.unwrap_or_else(|| class.split_whitespace().next().unwrap_or_default().to_string());
            (!name.is_empty()).then(|| Gpu::new(Vendor::of_text(&format!("{name} {class}")), name))
        })
        .collect()
}

pub fn video_controllers(text: &str) -> Vec<Gpu> {
    text.lines()
        .filter_map(|line| {
            let (name, id) = line.trim().trim_start_matches('"').trim_end_matches('"').split_once("\",\"")?;
            let id = id.to_ascii_uppercase();
            if !id.starts_with("PCI\\") && !id.starts_with("ACPI\\") {
                return None;
            }
            let pci = id.split_once("VEN_").and_then(|(_, rest)| u16::from_str_radix(rest.get(..4)?, 16).ok());
            let vendor = pci.map_or_else(|| Vendor::of_text(name), Vendor::of_pci);
            Some(Gpu { vendor, name: name.to_string(), driver: !name.starts_with("Microsoft Basic") })
        })
        .collect()
}

fn output_of(program: &str, args: &[&str]) -> String {
    let mut command = Command::new(program);
    command.args(args);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    command.output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
}

fn read_system() -> Vec<Gpu> {
    if cfg!(target_os = "macos") {
        ioreg(&output_of("/usr/sbin/ioreg", &["-rc", "IOAccelerator", "-d1"]))
    } else if cfg!(windows) {
        let query = "Get-CimInstance Win32_VideoController | Select-Object Name,PNPDeviceID | ConvertTo-Csv -NoTypeInformation";
        video_controllers(&output_of("powershell", &["-NoProfile", "-NonInteractive", "-Command", query]))
    } else {
        linux(Path::new("/"))
    }
}

pub fn system() -> Vec<Gpu> {
    static FOUND: OnceLock<Vec<Gpu>> = OnceLock::new();
    if cfg!(any(target_os = "macos", windows)) { FOUND.get_or_init(read_system).clone() } else { read_system() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: &str = "+-o AGXAcceleratorG13X  <class AGXAcceleratorG13X, id 0x1000009ad, registered, matched, active, busy 0 (6347 ms), retain 38>\n    {\n      \"vendor-id\" = <6b100000>\n      \"model\" = \"Apple M1 Pro\"\n    }\n";
    const INTEL_MAC: &str = "+-o IntelAccelerator  <class IntelAccelerator, id 0x1>\n    {\n    }\n+-o AMDRadeonX6000_AMDNavi14GraphicsAccelerator  <class x>\n    {\n    }\n";
    const WIN: &str = "\"Name\",\"PNPDeviceID\"\r\n\"NVIDIA GeForce RTX 2060\",\"PCI\\VEN_10DE&DEV_1E89&SUBSYS_3FC11458&REV_A1\\4&2283F625&0&0019\"\r\n\"Intel(R) UHD Graphics 770\",\"PCI\\VEN_8086&DEV_A780\\3&1\"\r\n\"Microsoft Remote Display Adapter\",\"SWD\\REMOTEDISPLAYENUM\\1\"\r\n";

    fn seen(gpus: &[Gpu]) -> Vec<(Vendor, &str)> {
        gpus.iter().map(|g| (g.vendor, g.name.as_str())).collect()
    }

    #[test]
    fn mac_and_windows_adapters_carry_their_vendor() {
        assert_eq!(seen(&ioreg(MAC)), [(Vendor::Apple, "Apple M1 Pro")]);
        assert_eq!(ioreg(INTEL_MAC).iter().map(|g| g.vendor).collect::<Vec<_>>(), [Vendor::Intel, Vendor::Amd]);
        assert_eq!(seen(&video_controllers(WIN)), [(Vendor::Nvidia, "NVIDIA GeForce RTX 2060"), (Vendor::Intel, "Intel(R) UHD Graphics 770")]);
        assert_eq!(caps(&video_controllers(WIN)), ["gpu", "gpu:nvidia", "gpu:intel"]);
        assert!(ioreg("").is_empty() && video_controllers("").is_empty());
    }

    #[test]
    fn this_machine_can_be_read() {
        println!("gpus {:?} caps {:?}", names(&system()), caps(&system()));
    }

    #[cfg(unix)]
    pub(crate) fn render_node(root: &Path, n: u32, vendor: Option<u16>, slot: &str) {
        let device = root.join(format!("sys/class/drm/renderD{n}/device"));
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(root.join("dev/dri")).unwrap();
        std::fs::write(root.join(format!("dev/dri/renderD{n}")), "").unwrap();
        std::fs::write(device.join("uevent"), format!("DRIVER=v3d\nPCI_SLOT_NAME={slot}\n")).unwrap();
        if let Some(v) = vendor {
            std::fs::write(device.join("vendor"), format!("0x{v:04x}\n")).unwrap();
            std::fs::write(device.join("device"), "0xa780\n").unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn every_mix_of_linux_cards_is_reported_once_each() {
        let cards = [Some(0x10de), Some(0x1002), Some(0x8086), None];
        for mask in 0..32u32 {
            let dir = tempfile::tempdir().unwrap();
            let mut want: Vec<String> = Vec::new();
            let cuda = mask & 16 != 0;
            for (i, vendor) in cards.iter().enumerate().filter(|(i, _)| mask & (1 << i) != 0) {
                let slot = format!("0000:0{i}:00.0");
                render_node(dir.path(), 128 + i as u32, *vendor, &slot);
                if i == 0 && cuda {
                    let proc = dir.path().join(format!("proc/driver/nvidia/gpus/{slot}"));
                    std::fs::create_dir_all(&proc).unwrap();
                    std::fs::write(proc.join("information"), "Model: \t\t NVIDIA RTX\n").unwrap();
                }
            }
            let got = linux(dir.path());
            assert_eq!(got.len(), (mask & 15).count_ones() as usize, "{mask}: {got:?}");
            if mask & 15 != 0 {
                want.push("gpu".into());
            }
            for (bit, cap) in [(1, "gpu:nvidia"), (2, "gpu:amd"), (4, "gpu:intel")] {
                if mask & bit != 0 && (bit != 1 || cuda) {
                    want.push(cap.into());
                }
            }
            let mut have = caps(&got);
            have.sort();
            want.sort();
            assert_eq!(have, want, "{mask}: {got:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_intel_render_node_is_named_after_its_vendor_and_ids() {
        let dir = tempfile::tempdir().unwrap();
        render_node(dir.path(), 128, Some(0x8086), "0000:00:02.0");
        assert_eq!(names(&linux(dir.path())), ["Intel GPU 8086:a780"]);
    }
}
