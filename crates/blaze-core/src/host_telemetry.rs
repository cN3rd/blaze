//! Process telemetry shared by the live-slot monitor and the split-pane HUD.

use std::io;

pub const MAX_CORES: usize = 128;

#[derive(Clone, Copy, Default)]
pub struct CoreTicks {
    user: u64,
    nice: u64,
    system: u64,
    idle: u64,
}

impl CoreTicks {
    pub const ZERO: Self = Self { user: 0, nice: 0, system: 0, idle: 0 };

    fn utilization_pct(self, next: Self) -> u8 {
        let busy = u128::from(next.user.saturating_sub(self.user))
            + u128::from(next.nice.saturating_sub(self.nice))
            + u128::from(next.system.saturating_sub(self.system));
        let total = busy + u128::from(next.idle.saturating_sub(self.idle));
        if total == 0 { 0 } else { ((busy * 100 + total / 2) / total).min(100) as u8 }
    }
}

pub fn compute_per_core_pct(prev: &[CoreTicks], curr: &[CoreTicks], out: &mut [u8]) -> usize {
    let count = prev.len().min(curr.len()).min(out.len());
    for (dst, (&p, &c)) in out.iter_mut().zip(prev.iter().zip(curr)).take(count) {
        *dst = p.utilization_pct(c);
    }
    count
}

fn parse_linux_proc_stat(data: &[u8], out: &mut [CoreTicks]) -> usize {
    let mut count = 0;
    for line in data.split(|&byte| byte == b'\n') {
        let Some(rest) = line.strip_prefix(b"cpu") else { continue };
        let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
        if digits == 0 { continue }
        let Some(tail) = rest.get(digits..) else { continue };
        if !matches!(tail.first(), Some(b' ' | b'\t')) { continue }
        let mut fields = [0u64; 8];
        let mut parsed = 0usize;
        for (dst, word) in fields.iter_mut().zip(tail.split(|&byte| byte == b' ' || byte == b'\t').filter(|word| !word.is_empty())) {
            let Some(value) = word.iter().try_fold(0u64, |value, &byte| {
                byte.is_ascii_digit().then(|| value.saturating_mul(10).saturating_add(u64::from(byte - b'0')))
            }) else { break };
            *dst = value;
            parsed += 1;
        }
        if parsed < 4 { continue }
        let Some(dst) = out.get_mut(count) else { break };
        *dst = CoreTicks {
            user: fields[0],
            nice: fields[1],
            system: fields[2].saturating_add(fields[5]).saturating_add(fields[6]).saturating_add(fields[7]),
            idle: fields[3].saturating_add(fields[4]),
        };
        count += 1;
    }
    count
}

#[cfg(target_os = "linux")]
pub fn sample_per_core_ticks(out: &mut [CoreTicks]) -> io::Result<usize> {
    use std::io::Read as _;
    let mut file = std::fs::File::open("/proc/stat")?;
    let mut data = [0u8; 32_768];
    let mut n = 0;
    loop {
        let Some(remaining) = data.get_mut(n..) else { break };
        if remaining.is_empty() { break }
        let read = file.read(remaining)?;
        if read == 0 { break }
        n += read;
    }
    if n == data.len() && file.read(&mut [0u8; 1])? != 0 {
        return Err(io::Error::other("/proc/stat exceeds the bounded CPU sample"));
    }
    Ok(parse_linux_proc_stat(&data[..n], out))
}

#[cfg(not(target_os = "linux"))]
pub fn sample_per_core_ticks(_: &mut [CoreTicks]) -> io::Result<usize> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "per-core CPU sampling requires /proc/stat"))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcTelemetry {
    pub cpu_time_ns: u64,
    pub phys_footprint_bytes: u64,
    pub rss_bytes: u64,
    pub disk_read_bytes: u64,
    pub disk_write_bytes: u64,
    pub threads: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcRates {
    pub proc_cpu_pct: u16,
    pub io_read_bps: u64,
    pub io_write_bps: u64,
}

fn rate(delta: u64, scale: u64, elapsed: u128) -> u64 {
    if elapsed == 0 { return 0 }
    let value = (u128::from(delta) * u128::from(scale) + elapsed / 2) / elapsed;
    u64::try_from(value).unwrap_or(u64::MAX)
}

pub fn compute_proc_rates(prev: ProcTelemetry, curr: ProcTelemetry, elapsed_ms: u64) -> ProcRates {
    let elapsed = u128::from(elapsed_ms);
    let cpu = rate(curr.cpu_time_ns.saturating_sub(prev.cpu_time_ns), 100,
        elapsed * 1_000_000);
    ProcRates {
        proc_cpu_pct: u16::try_from(cpu).unwrap_or(u16::MAX),
        io_read_bps: rate(curr.disk_read_bytes.saturating_sub(prev.disk_read_bytes), 1_000, elapsed),
        io_write_bps: rate(curr.disk_write_bytes.saturating_sub(prev.disk_write_bytes), 1_000, elapsed),
    }
}

#[cfg(target_os = "linux")]
fn read_proc(pid: u32, leaf: &str) -> io::Result<Vec<u8>> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    let path = format!("/proc/{pid}/{leaf}");
    std::fs::File::open(&path)?.take(4097).read_to_end(&mut bytes)?;
    if bytes.len() > 4096 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{path} exceeds 4096 bytes")));
    }
    Ok(bytes)
}

#[cfg(target_os = "linux")]
fn stat_fields(data: &[u8]) -> Option<impl Iterator<Item = &[u8]>> {
    let close = data.iter().rposition(|byte| *byte == b')')?;
    Some(data.get(close + 1..)?.split(|byte| byte.is_ascii_whitespace()).filter(|field| !field.is_empty()))
}

#[cfg(target_os = "linux")]
fn digits(data: &[u8]) -> Option<u64> {
    let digits = data.iter().take_while(|byte| byte.is_ascii_digit()).count();
    let token = data.get(..digits)?;
    if token.is_empty() { return None }
    token.iter().try_fold(0u64, |value, byte| value.checked_mul(10)?.checked_add(u64::from(byte - b'0')))
}

#[cfg(target_os = "linux")]
fn stat_sample(data: &[u8], ticks_per_sec: u64) -> Option<(u64, u32, u64)> {
    let mut fields = stat_fields(data)?;
    let user = digits(fields.nth(11)?)?;
    let system = digits(fields.next()?)?;
    let threads = u32::try_from(digits(fields.nth(4)?)?).ok()?;
    let start = digits(fields.nth(1)?)?;
    let to_ns = |ticks: u64| -> Option<u64> {
        if ticks_per_sec == 0 { return None }
        u64::try_from(u128::from(ticks) * 1_000_000_000 / u128::from(ticks_per_sec)).ok()
    };
    Some((to_ns(user.saturating_add(system))?, threads, to_ns(start)?))
}

#[cfg(target_os = "linux")]
fn field(data: &[u8], name: &[u8]) -> Option<u64> {
    data.split(|byte| *byte == b'\n').find_map(|line| {
        let (key, value) = line.split_once(|byte| *byte == b':')?;
        (key == name).then(|| digits(value.trim_ascii_start())).flatten()
    })
}

#[cfg(target_os = "linux")]
pub fn process_start_time_ns(pid: u32) -> Option<u64> {
    if i32::try_from(pid).ok()? <= 0 { return None }
    let data = read_proc(pid, "stat").ok()?;
    let ticks = rustix::param::clock_ticks_per_second();
    stat_sample(&data, ticks).map(|(_, _, start)| start)
}

#[cfg(target_os = "linux")]
pub fn sample_proc_telemetry(pid: i32) -> io::Result<ProcTelemetry> {
    let pid = u32::try_from(pid).ok().filter(|pid| *pid != 0)
        .ok_or(io::ErrorKind::InvalidInput)?;
    let stat = read_proc(pid, "stat")?;
    let (cpu_time_ns, stat_threads, _) = stat_sample(&stat, rustix::param::clock_ticks_per_second())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed process stat"))?;
    let status = read_proc(pid, "status")?;
    let io = read_proc(pid, "io")?;
    let rss_kb = field(&status, b"VmRSS").unwrap_or(0);
    let anon_kb = field(&status, b"RssAnon");
    let swap_kb = field(&status, b"VmSwap").unwrap_or(0);
    let footprint_kb = anon_kb.map_or(rss_kb, |anon| anon.saturating_add(swap_kb));
    Ok(ProcTelemetry {
        cpu_time_ns,
        phys_footprint_bytes: footprint_kb.saturating_mul(1024),
        rss_bytes: rss_kb.saturating_mul(1024),
        disk_read_bytes: field(&io, b"read_bytes").unwrap_or(0),
        disk_write_bytes: field(&io, b"write_bytes").unwrap_or(0),
        threads: field(&status, b"Threads").and_then(|n| u32::try_from(n).ok()).unwrap_or(stat_threads),
    })
}

#[cfg(not(target_os = "linux"))]
pub fn process_start_time_ns(_pid: u32) -> Option<u64> {
    None
}

#[cfg(not(target_os = "linux"))]
pub fn sample_proc_telemetry(_pid: i32) -> io::Result<ProcTelemetry> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "process telemetry requires procfs"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_core_ticks_skip_aggregate_and_bound_outputs() {
        let data = b"cpu 1000 20 300 5000 100\ncpu0 100 5 50 800 10 2 3 1\ncpu1 200 10 100 600 20\nintr 9\n";
        let mut cores = [CoreTicks::ZERO; 1];
        assert_eq!(parse_linux_proc_stat(data, &mut cores), 1);
        assert_eq!((cores[0].user, cores[0].nice, cores[0].system, cores[0].idle), (100, 5, 56, 810));
        let next = CoreTicks { user: 150, idle: 860, ..cores[0] };
        assert_eq!(cores[0].utilization_pct(next), 50);
        assert_eq!(cores[0].utilization_pct(cores[0]), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stat_comm_with_parentheses_and_field_order() {
        let mut row = b"1 (a ) b) S".to_vec();
        for field in 1..=19u32 {
            row.extend_from_slice(format!(" {}", if field == 11 { 100 } else if field == 12 { 50 }
                else if field == 17 { 3 } else if field == 19 { 900 } else { 0 }).as_bytes());
        }
        assert_eq!(stat_sample(&row, 100), Some((1_500_000_000, 3, 9_000_000_000)));
        assert_eq!(stat_sample(b"1 missing parentheses", 100), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn own_procfs_snapshot_has_a_start_and_live_thread() -> io::Result<()> {
        let pid = std::process::id();
        let sample = sample_proc_telemetry(i32::try_from(pid).map_err(io::Error::other)?)?;
        assert!(sample.threads >= 1);
        assert!(sample.rss_bytes > 0);
        assert!(process_start_time_ns(pid).is_some_and(|start| start > 0));
        Ok(())
    }

    #[test]
    fn rates_saturate_and_do_not_divide_by_zero() {
        let prev = ProcTelemetry::default();
        let curr = ProcTelemetry { cpu_time_ns: 2_000_000_000, disk_read_bytes: 4096, ..prev };
        assert_eq!(compute_proc_rates(prev, curr, 1000).proc_cpu_pct, 200);
        assert_eq!(compute_proc_rates(prev, curr, 0), ProcRates::default());
    }
}
