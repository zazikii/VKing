//! Process-level measurements for `--bench-idle`.

use std::time::Duration;

/// User plus system CPU time this process has used so far, across all its threads.
pub fn process_cpu_time() -> Duration {
    // SAFETY: `rusage` is plain old data, so a zeroed value is valid, and `getrusage` only
    // writes into the struct we pass for the duration of the call.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `RUSAGE_SELF` is a valid target and `usage` is a valid, writable `rusage`.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } != 0 {
        return Duration::ZERO;
    }
    timeval_to_duration(usage.ru_utime) + timeval_to_duration(usage.ru_stime)
}

fn timeval_to_duration(tv: libc::timeval) -> Duration {
    Duration::from_secs(tv.tv_sec.max(0) as u64) + Duration::from_micros(tv.tv_usec.max(0) as u64)
}

/// CPU use as a percentage of one core over `wall` time (`0.0` when no time passed).
pub fn cpu_percent(cpu: Duration, wall: Duration) -> f64 {
    if wall.is_zero() {
        return 0.0;
    }
    100.0 * cpu.as_secs_f64() / wall.as_secs_f64()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn cpu_percent_of_one_core() {
        assert_eq!(
            cpu_percent(Duration::from_millis(250), Duration::from_secs(10)),
            2.5
        );
    }

    #[test]
    fn cpu_percent_with_zero_wall_time_is_zero() {
        assert_eq!(cpu_percent(Duration::from_millis(5), Duration::ZERO), 0.0);
    }

    #[test]
    fn process_cpu_time_increases_with_work() {
        let before = process_cpu_time();
        let mut x = 0u64;
        for i in 0..30_000_000u64 {
            x = x.wrapping_add(i * i);
        }
        std::hint::black_box(x);
        assert!(process_cpu_time() > before);
    }
}
