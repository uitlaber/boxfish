//! How busy the server is: processor, memory and disks, read with one
//! command and nothing installed.

/// Counters since boot, memory, then the local disks. A system without
/// `/proc` answers with the disks alone.
pub(crate) const PROBE: &str = "head -n 1 /proc/stat 2>/dev/null; \
    grep -E '^(MemTotal|MemAvailable|MemFree|Buffers|Cached):' /proc/meminfo 2>/dev/null; \
    echo BOXFISH_DF; \
    env LC_ALL=C df -kPl 2>/dev/null || env LC_ALL=C df -kP / 2>/dev/null";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuTime {
    pub busy: u64,
    pub total: u64,
}

impl CpuTime {
    /// Percent of the time between two looks.
    pub fn since(&self, before: &CpuTime) -> Option<u8> {
        let total = self.total.checked_sub(before.total).filter(|t| *t > 0)?;
        let busy = self.busy.checked_sub(before.busy)?.min(total);
        Some((busy * 100 / total) as u8)
    }
}

/// In kilobytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    pub used: u64,
    pub total: u64,
}

impl Memory {
    pub fn percent(&self) -> u8 {
        (self.used * 100 / self.total.max(1)).min(100) as u8
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disk {
    pub mount: String,
    /// As `df` counts it: without what is reserved for root.
    pub percent: u8,
    pub used_kb: u64,
    pub free_kb: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerStats {
    pub cpu: Option<CpuTime>,
    pub memory: Option<Memory>,
    /// The fullest one first.
    pub disks: Vec<Disk>,
}

fn cpu(line: &str) -> Option<CpuTime> {
    let mut words = line.split_whitespace();
    if words.next()? != "cpu" {
        return None;
    }
    // user nice system idle iowait irq softirq steal; the guest times after
    // them are already in user and nice.
    let times: Vec<u64> = words.take(8).map_while(|word| word.parse().ok()).collect();
    if times.len() < 4 {
        return None;
    }
    let total = times.iter().sum();
    let idle = times[3] + times.get(4).copied().unwrap_or(0);
    Some(CpuTime {
        busy: total - idle,
        total,
    })
}

fn memory(text: &str) -> Option<Memory> {
    let value = |name: &str| -> Option<u64> {
        let line = text.lines().find_map(|line| line.strip_prefix(name))?;
        line.strip_prefix(':')?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    };
    let total = value("MemTotal").filter(|total| *total > 0)?;
    // Kernels before 3.14 do not say what is available.
    let available = value("MemAvailable").or_else(|| {
        let cache = value("Buffers").unwrap_or(0) + value("Cached").unwrap_or(0);
        Some(value("MemFree")? + cache)
    })?;
    Some(Memory {
        used: total.saturating_sub(available),
        total,
    })
}

fn disk(line: &str) -> Option<Disk> {
    // The mount point comes last and may hold spaces.
    let mut words = line.split_whitespace();
    let device = words.next()?;
    let _size: u64 = words.next()?.parse().ok()?;
    let used_kb = words.next()?.parse().ok()?;
    let free_kb = words.next()?.parse().ok()?;
    let percent = words.next()?.strip_suffix('%')?.parse().ok()?;
    let mount = words.collect::<Vec<_>>().join(" ");
    // Images are always full, and what is not a device is not a disk; the
    // root counts whatever it stands on.
    let real = device.starts_with("/dev/") && !device.starts_with("/dev/loop");
    let service = ["/boot", "/snap", "/System/Volumes"]
        .iter()
        .any(|dir| mount.starts_with(dir));
    (mount == "/" || real && !service).then_some(Disk {
        mount,
        percent,
        used_kb,
        free_kb,
    })
}

/// Parses the output of the probe. `None` when nothing is recognised.
pub fn parse_stats(output: &str) -> Option<ServerStats> {
    let (system, disks) = output.split_once("BOXFISH_DF")?;
    let mut disks: Vec<Disk> = disks.lines().filter_map(disk).collect();
    disks.sort_by(|a, b| b.percent.cmp(&a.percent).then(a.mount.cmp(&b.mount)));
    let stats = ServerStats {
        cpu: system.lines().find_map(cpu),
        memory: memory(system),
        disks,
    };
    let known = stats.cpu.is_some() || stats.memory.is_some() || !stats.disks.is_empty();
    known.then_some(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINUX: &str = "cpu  100 0 50 800 50 0 0 0 30 0\n\
        MemTotal:       16000000 kB\nMemFree:         1000000 kB\n\
        MemAvailable:   12000000 kB\nBuffers:  1 kB\nCached:  2 kB\nBOXFISH_DF\n\
        Filesystem     1024-blocks     Used Available Capacity Mounted on\n\
        udev               8000000        0   8000000       0% /dev\n\
        /dev/sda1        100000000 40000000  60000000      40% /\n\
        tmpfs              1600000  1600000         0     100% /run\n\
        /dev/loop3           60000    60000         0     100% /snap/core/1\n\
        /dev/sda15          100000    99000      1000      99% /boot/efi\n\
        /dev/sdb1        500000000 455000000 45000000      91% /srv/my data\n";

    #[test]
    fn reads_a_linux_server() {
        let stats = parse_stats(LINUX).unwrap();
        let first = stats.cpu.unwrap();
        assert_eq!((first.busy, first.total), (150, 1000));
        assert_eq!(stats.memory.unwrap().percent(), 25);
        let disks: Vec<_> = stats
            .disks
            .iter()
            .map(|disk| (disk.mount.as_str(), disk.percent))
            .collect();
        assert_eq!(disks, [("/srv/my data", 91), ("/", 40)]);

        let later = CpuTime {
            busy: 181,
            total: 1100,
        };
        assert_eq!(later.since(&first), Some(31));
        // The counters started again, or nothing went by.
        assert_eq!(first.since(&later), None);
        assert_eq!(first.since(&first), None);
    }

    #[test]
    fn makes_do_with_less() {
        // A container on overlay, an old kernel.
        let stats = parse_stats(
            "MemTotal: 1000 kB\nMemFree: 100 kB\nBuffers: 100 kB\nCached: 300 kB\nBOXFISH_DF\n\
             overlay 100 50 50 50% /\n",
        )
        .unwrap();
        assert_eq!(stats.cpu, None);
        assert_eq!(stats.memory.unwrap().used, 500);
        assert_eq!(stats.disks.len(), 1);
        // No /proc: the disks alone.
        let mac = "BOXFISH_DF\n/dev/disk3s1s1 971350180 10485760 480000000 3% /\n\
            /dev/disk3s6 971350180 1 480000000 1% /System/Volumes/VM\n";
        assert_eq!(parse_stats(mac).unwrap().disks.len(), 1);
        for nothing in [
            "",
            "BOXFISH_DF\n",
            "'head' is not recognized",
            "cpu 1 2 3 4",
        ] {
            assert_eq!(parse_stats(nothing), None, "{nothing}");
        }
    }
}
