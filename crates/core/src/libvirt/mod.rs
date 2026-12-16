pub mod events;
pub mod parse;
pub mod stats;
mod stats_schedule;
pub mod worker;

pub use worker::{ALLOWED_LOCAL_URIS, LibvirtBackend, validate_local_uri};

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::backend::{Backend, BackendEvent, DeleteOptions};
    use crate::model::VmState;

    #[test]
    fn test_driver_list_lifecycle_and_events() {
        let backend =
            LibvirtBackend::connect("test:///default").expect("connect to libvirt test:///default");
        let events = backend.events();

        let vms = backend.list_vms().expect("list_vms");
        assert!(!vms.is_empty(), "test:///default should have a default VM");
        let first = &vms[0];
        assert_eq!(first.state, VmState::Running);

        // Pause -> Resume -> Force Off -> Start round-trip
        backend.pause_vm(&first.uuid).expect("pause");
        let paused = backend
            .list_vms()
            .unwrap()
            .into_iter()
            .find(|v| v.uuid == first.uuid)
            .unwrap();
        assert_eq!(paused.state, VmState::Paused);

        backend.resume_vm(&first.uuid).expect("resume");
        let running = backend
            .list_vms()
            .unwrap()
            .into_iter()
            .find(|v| v.uuid == first.uuid)
            .unwrap();
        assert_eq!(running.state, VmState::Running);

        backend.force_off_vm(&first.uuid).expect("force_off");
        let stopped = backend
            .list_vms()
            .unwrap()
            .into_iter()
            .find(|v| v.uuid == first.uuid)
            .unwrap();
        assert_eq!(stopped.state, VmState::ShutOff);

        backend.start_vm(&first.uuid).expect("start");
        let restarted = backend
            .list_vms()
            .unwrap()
            .into_iter()
            .find(|v| v.uuid == first.uuid)
            .unwrap();
        assert_eq!(restarted.state, VmState::Running);

        // Confirm lifecycle / list refresh events arrived without polling.
        let mut saw_update = false;
        while let Ok(ev) = events.try_recv() {
            if matches!(
                ev,
                BackendEvent::DomainListUpdated(_) | BackendEvent::DomainLifecycle { .. }
            ) {
                saw_update = true;
            }
        }
        assert!(
            saw_update,
            "expected pushed events from libvirt worker/event loop"
        );
    }

    #[test]
    fn test_driver_bulk_stats_visibility_gating() {
        let backend = LibvirtBackend::connect("test:///default").expect("connect");
        let events = backend.events();

        // Drain initial events.
        while events.try_recv().is_ok() {}

        backend.set_stats_visible(true);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut got_stats = false;
        while std::time::Instant::now() < deadline {
            if let Ok(BackendEvent::StatsUpdated(map)) = events.try_recv() {
                assert!(!map.is_empty());
                got_stats = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(got_stats, "expected bulk stats when visible");
        backend.set_stats_visible(false);
    }

    #[test]
    fn test_driver_define_snapshots_and_delete() {
        let backend = LibvirtBackend::connect("test:///default").expect("connect");
        let xml = r#"
            <domain type='test'>
              <name>vmui-test-unit</name>
              <memory unit='MiB'>512</memory>
              <vcpu>2</vcpu>
              <os><type arch='x86_64'>hvm</type></os>
            </domain>
        "#;
        let created = backend
            .define_vm_xml(xml, false)
            .expect("define vmui-test-unit");
        assert_eq!(created.name, "vmui-test-unit");

        backend
            .create_snapshot(&created.uuid, "snap-1", "initial state")
            .expect("create snapshot");
        let snaps = backend.list_snapshots(&created.uuid).expect("list snaps");
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].name, "snap-1");
        assert_eq!(snaps[0].description, "initial state");

        backend
            .restore_snapshot(&created.uuid, "snap-1")
            .expect("restore snapshot");
        backend
            .delete_snapshot(&created.uuid, "snap-1")
            .expect("delete snapshot");
        assert!(backend.list_snapshots(&created.uuid).unwrap().is_empty());

        backend
            .delete_vm(&created.uuid, DeleteOptions::default())
            .expect("delete vm");
        assert!(
            backend
                .list_vms()
                .unwrap()
                .iter()
                .all(|v| v.uuid != created.uuid)
        );
    }

    #[test]
    fn test_driver_auto_provisions_missing_storage_pool() {
        let backend = LibvirtBackend::connect("test:///default").expect("connect");
        let pool_dir = std::path::Path::new("/var/lib/libvirt/images");
        let vol_path = backend
            .create_qcow2_volume(pool_dir, "vmui-test-disk.qcow2", 20)
            .expect("auto-provision default pool and create qcow2 volume");
        assert_eq!(
            vol_path,
            std::path::PathBuf::from("/var/lib/libvirt/images/vmui-test-disk.qcow2")
        );

        // Creating a second volume with the same name must not collide or overwrite the first.
        let second_path = backend
            .create_qcow2_volume(pool_dir, "vmui-test-disk.qcow2", 20)
            .expect("auto-pick unique volume filename");
        assert_eq!(
            second_path,
            std::path::PathBuf::from("/var/lib/libvirt/images/vmui-test-disk-2.qcow2")
        );
    }

    #[test]
    fn refuses_remote_and_unknown_libvirt_uris() {
        for ok_uri in ["qemu:///system", "qemu:///session", "test:///default"] {
            assert!(
                validate_local_uri(ok_uri).is_ok(),
                "expected '{ok_uri}' to be accepted"
            );
        }
        for bad_uri in [
            "qemu+ssh://host/system",
            "qemu+tls://example.com/system",
            "qemu+tcp://127.0.0.1/system",
            "qemu:///system?socket=/tmp/foo",
            "",
        ] {
            assert!(
                validate_local_uri(bad_uri).is_err(),
                "expected '{bad_uri}' to be rejected"
            );
            assert!(
                LibvirtBackend::connect(bad_uri).is_err(),
                "expected connect('{bad_uri}') to fail before opening libvirt"
            );
        }
    }
}
