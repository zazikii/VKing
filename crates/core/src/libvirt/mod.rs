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

    #[test]
    fn custom_folder_disk_is_created_in_its_own_pool_and_deletable() {
        let backend = LibvirtBackend::connect("test:///default").expect("connect");
        let dir = std::env::temp_dir().join(format!("vking-test-folder-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let checked = backend.check_storage_dir(&dir, crate::storage::GIB);
        let disk = backend.create_qcow2_volume(&dir, "vking-test-folder.qcow2", 1);
        let deleted = disk.as_ref().ok().map(|path| backend.delete_volume(path));
        std::fs::remove_dir(&dir).unwrap();

        assert!(checked.is_ok(), "temp folder must pass: {checked:?}");
        assert_eq!(disk.unwrap(), dir.join("vking-test-folder.qcow2"));
        assert!(
            matches!(deleted, Some(Ok(()))),
            "libvirt deletes it: {deleted:?}"
        );
    }

    #[test]
    fn failed_vm_definition_deletes_the_new_disk() {
        let backend = LibvirtBackend::connect("test:///default").expect("connect");
        let dir = std::env::temp_dir().join(format!("vking-test-cleanup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // test:///default already has a domain named "test", so defining another one fails
        // after the disk was created (like libvirt finding no matching firmware).
        let spec = crate::model::CreateVmSpec {
            name: "test".into(),
            os: crate::model::GuestOs::Linux,
            iso_path: "/isos/linux.iso".into(),
            virtio_win_iso: None,
            vcpus: 1,
            memory_mib: 1024,
            disk_size_gib: 1,
            storage_dir: dir.clone(),
            enable_3d_accel: false,
            enable_venus_experimental: false,
            rendernode: None,
            start_immediately: false,
            auto_install: None,
        };
        let caps = crate::capabilities::parse_domain_capabilities("");

        let created = crate::vm_builder::create_vm(&*backend, &spec, &caps);
        // Had the failed attempt left `test.qcow2` behind, the retry would get `test-2.qcow2`.
        let retry = backend.create_qcow2_volume(&dir, "test.qcow2", 1);
        if let Ok(path) = &retry {
            let _ = backend.delete_volume(path);
        }
        std::fs::remove_dir(&dir).unwrap();

        assert!(created.is_err(), "defining a second 'test' must fail");
        assert_eq!(retry.unwrap(), dir.join("test.qcow2"));
    }

    #[test]
    fn same_named_folders_get_separate_pools() {
        let backend = LibvirtBackend::connect("test:///default").expect("connect");
        let base = std::env::temp_dir().join(format!("vking-test-dup-{}", std::process::id()));
        let first = base.join("a").join("vms");
        let second = base.join("b").join("vms");

        let first_disk = backend
            .create_qcow2_volume(&first, "vking-test-dup.qcow2", 1)
            .expect("first folder");
        let second_disk = backend
            .create_qcow2_volume(&second, "vking-test-dup.qcow2", 1)
            .expect("second folder");

        assert_eq!(first_disk, first.join("vking-test-dup.qcow2"));
        assert_eq!(second_disk, second.join("vking-test-dup.qcow2"));
    }

    #[test]
    fn check_storage_dir_refuses_missing_folder() {
        let backend = LibvirtBackend::connect("test:///default").expect("connect");
        let err = backend
            .check_storage_dir(std::path::Path::new("/nonexistent/vking-test"), 0)
            .unwrap_err();
        assert!(err.to_string().contains("does not exist"), "{err}");
    }

    #[test]
    fn known_pool_waives_the_write_check() {
        // SAFETY: `geteuid` has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return; // root can write anywhere; nothing to learn.
        }
        let backend = LibvirtBackend::connect("test:///default").expect("connect");
        let usr = std::path::Path::new("/usr");
        let before = backend.check_storage_dir(usr, 0).unwrap_err();
        assert!(before.to_string().contains("You can't write"), "{before}");

        // The test driver keeps pools and volumes in memory; nothing is written to /usr.
        backend
            .create_qcow2_volume(usr, "vking-test-usr.qcow2", 1)
            .expect("test driver pool at /usr");
        backend
            .check_storage_dir(usr, 0)
            .expect("libvirt writes into its own pool");
    }
}
