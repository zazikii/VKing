//! Single bulk statistics collection via `virConnectGetAllDomainStats`.

use std::collections::HashMap;
use std::ffi::CStr;
use std::ptr;
use std::time::Instant;

use virt::connect::Connect;

use crate::model::VmStats;

#[derive(Debug, Clone, Copy)]
struct RawSample {
    at: Instant,
    cpu_time_ns: u64,
    disk_rd_bytes: u64,
    disk_wr_bytes: u64,
    net_rx_bytes: u64,
    net_tx_bytes: u64,
}

#[derive(Default)]
pub struct StatsTracker {
    prev: HashMap<String, RawSample>,
}

impl StatsTracker {
    /// Collect stats for ALL VMs in one libvirt bulk call (`virConnectGetAllDomainStats`).
    pub fn sample_all(&mut self, conn: &Connect) -> Result<HashMap<String, VmStats>, String> {
        let stats_mask = virt_sys::VIR_DOMAIN_STATS_STATE
            | virt_sys::VIR_DOMAIN_STATS_CPU_TOTAL
            | virt_sys::VIR_DOMAIN_STATS_BALLOON
            | virt_sys::VIR_DOMAIN_STATS_VCPU
            | virt_sys::VIR_DOMAIN_STATS_BLOCK
            | virt_sys::VIR_DOMAIN_STATS_INTERFACE;

        let mut records_ptr: *mut virt_sys::virDomainStatsRecordPtr = ptr::null_mut();
        // SAFETY: `records_ptr` is populated by libvirt and freed via `virDomainStatsRecordListFree`.
        let count = unsafe {
            virt_sys::virConnectGetAllDomainStats(conn.as_ptr(), stats_mask, &mut records_ptr, 0)
        };

        if count < 0 {
            let err = virt::error::Error::last_error();
            // `test:///default` does not implement `virConnectGetAllDomainStats`; degrade cleanly only there.
            if conn
                .uri()
                .map(|u| u.starts_with("test://"))
                .unwrap_or(false)
            {
                return Ok(self.sample_test_driver_fallback(conn));
            }
            return Err(format!("virConnectGetAllDomainStats failed: {err}"));
        }

        let now = Instant::now();
        let mut results = HashMap::with_capacity(count as usize);

        if !records_ptr.is_null() && count > 0 {
            // SAFETY: libvirt returns an array of `count` non-null `virDomainStatsRecordPtr` entries.
            let slice = unsafe { std::slice::from_raw_parts(records_ptr, count as usize) };
            for &rec_ptr in slice {
                if rec_ptr.is_null() {
                    continue;
                }
                let rec = unsafe { &*rec_ptr };
                if rec.dom.is_null() {
                    continue;
                }

                let Some(uuid) = domain_ptr_uuid(rec.dom) else {
                    continue;
                };

                let mut state_raw: i32 = -1;
                let mut cpu_time_ns: u64 = 0;
                let mut vcpus: u32 = 1;
                let mut balloon_current_kib: u64 = 0;
                let mut balloon_max_kib: u64 = 0;
                let mut balloon_rss_kib: Option<u64> = None;
                let mut balloon_avail_kib: Option<u64> = None;
                let mut balloon_usable_kib: Option<u64> = None;
                let mut disk_rd_bytes: u64 = 0;
                let mut disk_wr_bytes: u64 = 0;
                let mut net_rx_bytes: u64 = 0;
                let mut net_tx_bytes: u64 = 0;

                if !rec.params.is_null() && rec.nparams > 0 {
                    let params =
                        unsafe { std::slice::from_raw_parts(rec.params, rec.nparams as usize) };
                    for p in params {
                        let key = unsafe { CStr::from_ptr(p.field.as_ptr()) }.to_string_lossy();
                        match key.as_ref() {
                            "state.state" => {
                                if let Some(v) = param_as_i64(p) {
                                    state_raw = v as i32;
                                }
                            }
                            "cpu.time" => {
                                if let Some(v) = param_as_u64(p) {
                                    cpu_time_ns = v;
                                }
                            }
                            "vcpu.current" => {
                                if let Some(v) = param_as_u64(p) {
                                    vcpus = (v as u32).max(1);
                                }
                            }
                            "balloon.current" => {
                                if let Some(v) = param_as_u64(p) {
                                    balloon_current_kib = v;
                                }
                            }
                            "balloon.maximum" => {
                                if let Some(v) = param_as_u64(p) {
                                    balloon_max_kib = v;
                                }
                            }
                            "balloon.rss" => {
                                balloon_rss_kib = param_as_u64(p);
                            }
                            "balloon.available" => {
                                balloon_avail_kib = param_as_u64(p);
                            }
                            "balloon.usable" => {
                                balloon_usable_kib = param_as_u64(p);
                            }
                            k if k.starts_with("block.") && k.ends_with(".rd.bytes") => {
                                if let Some(v) = param_as_u64(p) {
                                    disk_rd_bytes = disk_rd_bytes.saturating_add(v);
                                }
                            }
                            k if k.starts_with("block.") && k.ends_with(".wr.bytes") => {
                                if let Some(v) = param_as_u64(p) {
                                    disk_wr_bytes = disk_wr_bytes.saturating_add(v);
                                }
                            }
                            k if k.starts_with("net.") && k.ends_with(".rx.bytes") => {
                                if let Some(v) = param_as_u64(p) {
                                    net_rx_bytes = net_rx_bytes.saturating_add(v);
                                }
                            }
                            k if k.starts_with("net.") && k.ends_with(".tx.bytes") => {
                                if let Some(v) = param_as_u64(p) {
                                    net_tx_bytes = net_tx_bytes.saturating_add(v);
                                }
                            }
                            _ => {}
                        }
                    }
                }

                let is_running = state_raw == virt_sys::VIR_DOMAIN_RUNNING as i32;
                let ram_total_kib = if balloon_current_kib > 0 {
                    balloon_current_kib
                } else {
                    balloon_max_kib
                };
                let ram_used_kib = if !is_running {
                    0
                } else if let (Some(avail), Some(usable)) = (balloon_avail_kib, balloon_usable_kib)
                {
                    avail.saturating_sub(usable)
                } else if let Some(rss) = balloon_rss_kib {
                    rss.min(ram_total_kib.max(rss))
                } else {
                    ram_total_kib
                };

                let sample = RawSample {
                    at: now,
                    cpu_time_ns,
                    disk_rd_bytes,
                    disk_wr_bytes,
                    net_rx_bytes,
                    net_tx_bytes,
                };

                let stats = if is_running {
                    if let Some(prev) = self.prev.get(&uuid) {
                        let elapsed = now.duration_since(prev.at).as_secs_f64();
                        if elapsed > 0.05 {
                            let d_cpu = cpu_time_ns.saturating_sub(prev.cpu_time_ns) as f64;
                            let denom = elapsed * 1_000_000_000.0 * f64::from(vcpus);
                            let cpu_percent = ((d_cpu / denom) * 100.0).clamp(0.0, 100.0);
                            VmStats {
                                cpu_percent,
                                ram_used_mib: ram_used_kib / 1024,
                                ram_total_mib: ram_total_kib / 1024,
                                disk_read_bps: (disk_rd_bytes.saturating_sub(prev.disk_rd_bytes)
                                    as f64
                                    / elapsed)
                                    as u64,
                                disk_write_bps: (disk_wr_bytes.saturating_sub(prev.disk_wr_bytes)
                                    as f64
                                    / elapsed)
                                    as u64,
                                net_rx_bps: (net_rx_bytes.saturating_sub(prev.net_rx_bytes) as f64
                                    / elapsed) as u64,
                                net_tx_bps: (net_tx_bytes.saturating_sub(prev.net_tx_bytes) as f64
                                    / elapsed) as u64,
                            }
                        } else {
                            VmStats {
                                ram_used_mib: ram_used_kib / 1024,
                                ram_total_mib: ram_total_kib / 1024,
                                ..VmStats::default()
                            }
                        }
                    } else {
                        VmStats {
                            ram_used_mib: ram_used_kib / 1024,
                            ram_total_mib: ram_total_kib / 1024,
                            ..VmStats::default()
                        }
                    }
                } else {
                    VmStats {
                        ram_total_mib: ram_total_kib / 1024,
                        ..VmStats::default()
                    }
                };

                self.prev.insert(uuid.clone(), sample);
                results.insert(uuid, stats);
            }
        }

        if !records_ptr.is_null() {
            // SAFETY: Matches allocation from `virConnectGetAllDomainStats`.
            unsafe {
                virt_sys::virDomainStatsRecordListFree(records_ptr);
            }
        }

        self.prev.retain(|uuid, _| results.contains_key(uuid));
        Ok(results)
    }

    fn sample_test_driver_fallback(&mut self, conn: &Connect) -> HashMap<String, VmStats> {
        let mut results = HashMap::new();
        let Ok(domains) = conn.list_all_domains(0) else {
            return results;
        };
        let now = Instant::now();
        for dom in domains {
            let Ok(uuid) = dom.uuid_string() else {
                continue;
            };
            let Ok(info) = dom.info() else {
                continue;
            };
            let is_running = matches!(
                info.state,
                virt::enumutil::Enum::Known(virt::domain::DomainState::Running)
            );
            let sample = RawSample {
                at: now,
                cpu_time_ns: info.cpu_time,
                disk_rd_bytes: 0,
                disk_wr_bytes: 0,
                net_rx_bytes: 0,
                net_tx_bytes: 0,
            };
            let cpu_percent = if is_running {
                if let Some(prev) = self.prev.get(&uuid) {
                    let elapsed = now.duration_since(prev.at).as_secs_f64();
                    if elapsed > 0.05 {
                        let d_cpu = info.cpu_time.saturating_sub(prev.cpu_time_ns) as f64;
                        let vcpus = f64::from(info.nr_virt_cpu.max(1));
                        ((d_cpu / (elapsed * 1_000_000_000.0 * vcpus)) * 100.0).clamp(0.0, 100.0)
                    } else {
                        0.0
                    }
                } else {
                    0.0
                }
            } else {
                0.0
            };

            self.prev.insert(uuid.clone(), sample);
            results.insert(
                uuid,
                VmStats {
                    cpu_percent,
                    ram_used_mib: if is_running { info.memory / 1024 } else { 0 },
                    ram_total_mib: info.max_mem / 1024,
                    ..VmStats::default()
                },
            );
        }
        results
    }
}

fn domain_ptr_uuid(dom: virt_sys::virDomainPtr) -> Option<String> {
    let mut buf = [0 as std::ffi::c_char; virt_sys::VIR_UUID_STRING_BUFLEN as usize];
    // SAFETY: `buf` has size `VIR_UUID_STRING_BUFLEN` as required by libvirt.
    let rc = unsafe { virt_sys::virDomainGetUUIDString(dom, buf.as_mut_ptr()) };
    if rc == 0 {
        let s = unsafe { CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        Some(s)
    } else {
        None
    }
}

fn param_as_u64(p: &virt_sys::virTypedParameter) -> Option<u64> {
    // SAFETY: Union variant is checked against libvirt's `p.type_` discriminator.
    unsafe {
        match p.type_ as u32 {
            x if x == virt_sys::VIR_TYPED_PARAM_ULLONG => Some(p.value.ul),
            x if x == virt_sys::VIR_TYPED_PARAM_LLONG => u64::try_from(p.value.l).ok(),
            x if x == virt_sys::VIR_TYPED_PARAM_UINT => Some(u64::from(p.value.ui)),
            x if x == virt_sys::VIR_TYPED_PARAM_INT => u64::try_from(p.value.i).ok(),
            _ => None,
        }
    }
}

fn param_as_i64(p: &virt_sys::virTypedParameter) -> Option<i64> {
    // SAFETY: Union variant is checked against libvirt's `p.type_` discriminator.
    unsafe {
        match p.type_ as u32 {
            x if x == virt_sys::VIR_TYPED_PARAM_INT => Some(i64::from(p.value.i)),
            x if x == virt_sys::VIR_TYPED_PARAM_UINT => Some(i64::from(p.value.ui)),
            x if x == virt_sys::VIR_TYPED_PARAM_LLONG => Some(p.value.l),
            x if x == virt_sys::VIR_TYPED_PARAM_ULLONG => i64::try_from(p.value.ul).ok(),
            _ => None,
        }
    }
}
