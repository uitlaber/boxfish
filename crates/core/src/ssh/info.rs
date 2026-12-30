//! What a server is and how it is doing, read with one command and nothing
//! installed. What a system does not tell stays empty.

use super::stats::{self, Disk, Memory};
use super::{clean_text, os, parse_os, parse_stats};

/// The parts of the answer stand under these lines.
const KERNEL: &str = "BOXFISH_KERNEL";
const UPTIME: &str = "BOXFISH_UPTIME";
const LOAD: &str = "BOXFISH_LOAD";
const CORES: &str = "BOXFISH_CORES";
const SWAP: &str = "BOXFISH_SWAP";
const STATS: &str = "BOXFISH_STATS";

/// Linux answers from `/proc`; macOS and BSD from `sysctl` where they can.
pub(crate) fn command() -> String {
    format!(
        "{{ {os}; }}; echo; echo {KERNEL}; uname -sr 2>/dev/null; \
         echo {UPTIME}; cat /proc/uptime 2>/dev/null \
         || {{ sysctl -n kern.boottime && date +%s; }} 2>/dev/null; \
         echo {LOAD}; cat /proc/loadavg 2>/dev/null || sysctl -n vm.loadavg 2>/dev/null; \
         echo {CORES}; getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null; \
         echo {SWAP}; grep -E '^Swap(Total|Free):' /proc/meminfo 2>/dev/null; \
         echo {STATS}; {stats}",
        os = os::PROBE,
        stats = stats::PROBE,
    )
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServerInfo {
    pub os: Option<String>,
    pub kernel: Option<String>,
    pub uptime_seconds: Option<u64>,
    pub cpu_cores: Option<u32>,
    /// Over 1, 5 and 15 minutes.
    pub load: Option<[f32; 3]>,
    pub memory: Option<Memory>,
    pub swap: Option<Memory>,
    pub disks: Vec<Disk>,
}

/// The lines under a mark, up to the next one.
fn part<'a>(output: &'a str, mark: &str) -> &'a str {
    let Some((_, rest)) = output.split_once(&format!("{mark}\n")) else {
        return "";
    };
    let next = [KERNEL, UPTIME, LOAD, CORES, SWAP, STATS]
        .iter()
        .filter_map(|mark| rest.find(mark))
        .min();
    next.map_or(rest, |end| &rest[..end])
}

/// `/proc/uptime`, or the boot time of macOS and BSD with the time of now.
fn uptime(text: &str) -> Option<u64> {
    if let Some((_, boot)) = text.split_once("sec = ") {
        let boot: u64 = boot.split(',').next()?.trim().parse().ok()?;
        let now: u64 = text.trim().lines().last()?.trim().parse().ok()?;
        return now.checked_sub(boot);
    }
    let seconds: f64 = text.split_whitespace().next()?.parse().ok()?;
    (seconds >= 0.).then_some(seconds as u64)
}

/// `0.10 0.20 0.30 1/200 12345`, or `{ 0.10 0.20 0.30 }`, on macOS and BSD
/// with commas when the language of the account writes them so.
fn load(text: &str) -> Option<[f32; 3]> {
    let mut words = text
        .split_whitespace()
        .filter(|word| *word != "{")
        .map_while(|word| {
            let load = word.replace(',', ".").parse::<f32>().ok();
            load.filter(|load| load.is_finite())
        });
    Some([words.next()?, words.next()?, words.next()?])
}

fn swap(text: &str) -> Option<Memory> {
    let value = |name: &str| -> Option<u64> {
        let line = text.lines().find_map(|line| line.strip_prefix(name))?;
        line.split_whitespace().next()?.parse().ok()
    };
    let total = value("SwapTotal:")?;
    Some(Memory {
        used: total.saturating_sub(value("SwapFree:")?),
        total,
    })
}

pub fn parse_info(output: &str) -> ServerInfo {
    let output = output.replace("\r\n", "\n");
    let text = |text: &str| Some(clean_text(text.trim())).filter(|text| !text.is_empty());
    let head = output.split(KERNEL).next().unwrap_or_default();
    let stats = output
        .split_once(&format!("{STATS}\n"))
        .and_then(|(_, stats)| parse_stats(stats));
    let (memory, mut disks) = stats.map_or((None, Vec::new()), |s| (s.memory, s.disks));
    for disk in &mut disks {
        disk.mount = clean_text(&disk.mount);
    }
    ServerInfo {
        os: parse_os(head).and_then(|os| text(&os.name)),
        kernel: text(part(&output, KERNEL)),
        uptime_seconds: uptime(part(&output, UPTIME)),
        cpu_cores: part(&output, CORES).trim().parse().ok(),
        load: load(part(&output, LOAD)),
        memory,
        swap: swap(part(&output, SWAP)),
        disks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_linux_server_is_read_whole() {
        let info = parse_info(
            "PRETTY_NAME=\"Ubuntu 24.04 LTS\"\nID=ubuntu\n\nBOXFISH_KERNEL\nLinux 6.8.0\n\
             BOXFISH_UPTIME\n93784.11 100.0\nBOXFISH_LOAD\n0.10 0.20 0.30 1/200 7\n\
             BOXFISH_CORES\n4\nBOXFISH_SWAP\nSwapTotal: 1000 kB\nSwapFree: 900 kB\n\
             BOXFISH_STATS\nMemTotal: 1000 kB\nMemAvailable: 750 kB\nBOXFISH_DF\n\
             /dev/sda1 100 40 60 40% /\n",
        );
        assert_eq!(info.os.as_deref(), Some("Ubuntu 24.04 LTS"));
        assert_eq!(info.kernel.as_deref(), Some("Linux 6.8.0"));
        assert_eq!(info.uptime_seconds, Some(93784));
        assert_eq!(info.cpu_cores, Some(4));
        assert_eq!(info.load, Some([0.1, 0.2, 0.3]));
        assert_eq!(info.memory.map(|m| (m.used, m.total)), Some((250, 1000)));
        assert_eq!(info.swap.map(|m| (m.used, m.total)), Some((100, 1000)));
        assert_eq!((info.disks[0].used_kb, info.disks[0].free_kb), (40, 60));
    }

    #[test]
    fn what_a_system_does_not_tell_stays_empty() {
        let mac = parse_info(
            "BOXFISH_UNAME\nDarwin 25.0.0\n\nBOXFISH_KERNEL\nDarwin 25.0.0\nBOXFISH_UPTIME\n\
             { sec = 1000, usec = 5 } Thu Jan  1\n1600\nBOXFISH_LOAD\n{ 1.50 1.00 0.50 }\n\
             BOXFISH_CORES\n8\nBOXFISH_SWAP\nBOXFISH_STATS\nBOXFISH_DF\n\
             /dev/disk3s1s1 971350180 10485760 480000000 3% /\n",
        );
        assert_eq!(mac.os.as_deref(), Some("Darwin 25.0.0"));
        assert_eq!(mac.uptime_seconds, Some(600));
        assert_eq!(mac.load, Some([1.5, 1.0, 0.5]));
        // `sysctl` writes numbers the way of the language of the account.
        assert_eq!(load("{ 1,50 1,00 0,50 }"), Some([1.5, 1.0, 0.5]));
        assert_eq!((mac.memory, mac.swap), (None, None));
        assert_eq!(mac.disks.len(), 1);
        assert_eq!(parse_info(""), ServerInfo::default());
        assert_eq!(
            parse_info("'echo' is not recognized"),
            ServerInfo::default()
        );
    }

    #[test]
    fn the_command_has_every_part() {
        let command = command();
        for mark in [KERNEL, UPTIME, LOAD, CORES, SWAP, STATS, "BOXFISH_DF"] {
            assert!(command.contains(mark), "{mark}");
        }
    }
}
