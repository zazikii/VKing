//! Domain XML generator for newly created Linux and Windows 11 VMs.
//!
//! Checks every default against `HostCapabilities`, downgrading unsupported features
//! cleanly and embedding human-readable `<fallback-note>` entries in `<metadata>` so
//! the VM details panel explains every deviation from the ideal defaults.

use std::path::Path;

use crate::auto_install::{AutoInstallInfo, AutoInstallState, auto_install_element_xml};
use crate::backend::Backend;
use crate::error::CoreResult;
use crate::libvirt::parse::xml_escape;
use crate::model::{CreateVmSpec, GuestOs, HostCapabilities, VmSummary};
use crate::storage::GIB;

/// Generated domain XML plus any fallback notes when a host lacked an ideal default.
#[derive(Debug, Clone)]
pub struct GeneratedVmXml {
    pub xml: String,
    pub fallback_notes: Vec<String>,
}

/// Check the disk folder, create the new VM's disk and define the VM. If libvirt refuses the VM
/// (e.g. no matching firmware), the new disk is deleted again so the attempt leaves nothing behind.
pub fn create_vm(
    backend: &dyn Backend,
    spec: &CreateVmSpec,
    caps: &HostCapabilities,
) -> CoreResult<VmSummary> {
    backend.check_storage_dir(&spec.storage_dir, spec.disk_size_gib.saturating_mul(GIB))?;
    let disk_path = backend.create_qcow2_volume(
        &spec.storage_dir,
        &format!("{}.qcow2", spec.name),
        spec.disk_size_gib,
    )?;
    let generated = build_new_vm_xml(spec, &disk_path, caps);
    backend
        .define_vm_xml(&generated.xml, true)
        .inspect_err(|_| {
            // The define error is what the user needs to see; a failed cleanup must not hide it.
            let _ = backend.delete_volume(&disk_path);
        })
}

/// Build optimal libvirt domain XML for a new VM, checking all defaults against `caps`.
pub fn build_new_vm_xml(
    spec: &CreateVmSpec,
    disk_path: &Path,
    caps: &HostCapabilities,
) -> GeneratedVmXml {
    let mut notes: Vec<String> = Vec::new();
    let vcpus = spec.vcpus.max(1);
    let net_queues = vcpus.clamp(1, 8);
    let mem_mib = spec.memory_mib.max(512);
    let domain_type = if caps.kvm_available { "kvm" } else { "qemu" };
    if !caps.kvm_available {
        notes.push("KVM (/dev/kvm) unavailable: fell back to software TCG emulation.".into());
    }

    // UEFI & Secure Boot (Windows 11)
    let os_xml = match (spec.os, caps.uefi_available, caps.secure_boot_available) {
        (GuestOs::Windows11, true, true) if caps.secure_boot_keys_available => {
            "  <os firmware='efi'>\n\
               <type arch='x86_64' machine='q35'>hvm</type>\n\
               <firmware>\n\
                 <feature enabled='yes' name='enrolled-keys'/>\n\
                 <feature enabled='yes' name='secure-boot'/>\n\
               </firmware>\n\
             </os>\n"
                .to_string()
        }
        // Asking for enrolled keys libvirt doesn't offer makes defining the VM fail.
        (GuestOs::Windows11, true, true) => {
            notes.push(
                "No firmware with Microsoft Secure Boot keys is installed: the VM gets Secure \
                 Boot firmware without enrolled keys, so Secure Boot stays off inside Windows."
                    .into(),
            );
            "  <os firmware='efi'>\n\
               <type arch='x86_64' machine='q35'>hvm</type>\n\
               <firmware>\n\
                 <feature enabled='yes' name='secure-boot'/>\n\
               </firmware>\n\
             </os>\n"
                .to_string()
        }
        (GuestOs::Windows11, true, false) => {
            notes.push(
                "Secure Boot firmware not advertised by libvirt: fell back to standard UEFI."
                    .into(),
            );
            "  <os firmware='efi'>\n\
               <type arch='x86_64' machine='q35'>hvm</type>\n\
             </os>\n"
                .to_string()
        }
        (_, true, _) => "  <os firmware='efi'>\n\
               <type arch='x86_64' machine='q35'>hvm</type>\n\
             </os>\n"
            .to_string(),
        (_, false, _) => {
            notes.push("UEFI firmware (OVMF) not detected: fell back to legacy SeaBIOS.".into());
            "  <os>\n\
               <type arch='x86_64' machine='q35'>hvm</type>\n\
             </os>\n"
                .to_string()
        }
    };

    // Disk I/O backend (`io_uring` preferred, fall back to `native`)
    let io_mode = if caps.io_uring_supported {
        "io_uring"
    } else {
        notes.push(
            "Host io_uring disabled or unsupported: disk I/O fell back to io='native'.".into(),
        );
        "native"
    };

    // Graphics & Video (D-Bus P2P + GL + VirtIO 3D/blob for Linux on Mesa GPUs; 2D SHM fallback for
    // Windows 11 or proprietary NVIDIA drivers where QEMU's GBM/EGL render-node init fails).
    let effective_rendernode: Option<String> = match &spec.rendernode {
        Some(node) if !node.is_empty() => Some(node.clone()),
        _ => caps
            .preferred_gl_render_node()
            .map(|n| n.path.to_string_lossy().to_string()),
    };

    let selected_node_is_nvidia_prop = effective_rendernode.as_deref().is_some_and(|path| {
        caps.render_nodes
            .iter()
            .any(|n| n.path.to_string_lossy() == path && n.is_nvidia_proprietary())
    });

    let use_gl_3d = spec.os == GuestOs::Linux
        && spec.enable_3d_accel
        && caps.dbus_graphics
        && caps.virtio_gpu_blob
        && (caps.virtio_gpu_3d || spec.rendernode.is_some());
    let use_venus = use_gl_3d && spec.enable_venus_experimental;

    if spec.os == GuestOs::Linux && !use_gl_3d {
        if caps.has_nvidia_proprietary_only() {
            notes.push(
                "Host GPU uses the proprietary NVIDIA driver (nvidia), where QEMU VirGL/EGL \
                 render-node init fails (EGL_NOT_INITIALIZED): using 2D D-Bus shared-memory \
                 display instead of DMABUF."
                    .into(),
            );
        } else if !spec.enable_3d_accel {
            notes.push(
                "3D acceleration disabled: using 2D D-Bus shared-memory display instead of DMABUF."
                    .into(),
            );
        } else {
            notes.push(
                "VirtIO-GPU 3D/blob or D-Bus GL unavailable on host: fell back to 2D display."
                    .into(),
            );
        }
    } else if use_gl_3d && selected_node_is_nvidia_prop {
        notes.push(
            "Selected render node uses the proprietary NVIDIA driver (nvidia): QEMU may fail \
             with EGL_NOT_INITIALIZED; disable 3D Acceleration in Edit if startup fails."
                .into(),
        );
    }
    if spec.os == GuestOs::Windows11 {
        notes.push(
            "Windows 11 guest: 3D acceleration is disabled by default (no verified Windows virtio-gpu 3D driver)."
                .into(),
        );
    }
    if spec.enable_venus_experimental && !use_venus {
        notes.push("Vulkan Venus (experimental) skipped because 3D/blob GL is not active.".into());
    }

    let rendernode_attr = match &effective_rendernode {
        Some(node) if !node.is_empty() => format!(" rendernode='{}'", xml_escape(node)),
        _ => String::new(),
    };

    let (graphics_xml, audio_xml) = if caps.dbus_graphics {
        let gl_xml = if use_gl_3d {
            format!("      <gl enable='yes'{rendernode_attr}/>\n")
        } else {
            String::new()
        };
        (
            format!("    <graphics type='dbus' p2p='yes'>\n{gl_xml}    </graphics>\n"),
            "    <sound model='ich9'/>\n    <audio id='1' type='dbus'/>\n".to_string(),
        )
    } else {
        notes.push("QEMU D-Bus display unavailable: fell back to local VNC.".into());
        (
            "    <graphics type='vnc' port='-1' autoport='yes' listen='127.0.0.1'/>\n".to_string(),
            "    <sound model='ich9'/>\n".to_string(),
        )
    };

    let video_xml = if use_gl_3d {
        "    <video>\n\
           <model type='virtio' heads='1' primary='yes' blob='on'>\n\
             <acceleration accel3d='yes'/>\n\
           </model>\n\
           <alias name='video0'/>\n\
         </video>\n"
            .to_string()
    } else {
        "    <video>\n\
           <model type='virtio' heads='1' primary='yes'/>\n\
         </video>\n"
            .to_string()
    };

    // Experimental Vulkan Venus via <qemu:override>
    let (qemu_ns, qemu_override_xml) = if use_venus {
        (
            " xmlns:qemu='http://libvirt.org/schemas/domain/qemu/1.0'",
            "  <qemu:override>\n\
               <qemu:device alias='video0'>\n\
                 <qemu:frontend>\n\
                   <qemu:property name='venus' type='bool' value='true'/>\n\
                   <qemu:property name='hostmem' type='unsigned' value='2147483648'/>\n\
                 </qemu:frontend>\n\
               </qemu:device>\n\
             </qemu:override>\n",
        )
    } else {
        ("", "")
    };

    // Windows 11 Hyper-V enlightenments, clock, TPM 2.0, and virtio-win ISO
    let (features_xml, clock_xml, tpm_xml, virtio_win_xml) = if spec.os == GuestOs::Windows11 {
        let features = "  <features>\n\
               <acpi/>\n\
               <apic/>\n\
               <hyperv mode='custom'>\n\
                 <relaxed state='on'/>\n\
                 <vapic state='on'/>\n\
                 <spinlocks state='on' retries='8191'/>\n\
                 <vpindex state='on'/>\n\
                 <synic state='on'/>\n\
                 <stimer state='on'/>\n\
                 <frequencies state='on'/>\n\
                 <tlbflush state='on'/>\n\
                 <ipi state='on'/>\n\
               </hyperv>\n\
               <smm state='on'/>\n\
             </features>\n";
        let clock = "  <clock offset='localtime'>\n\
               <timer name='rtc' tickpolicy='catchup'/>\n\
               <timer name='pit' tickpolicy='delay'/>\n\
               <timer name='hpet' present='no'/>\n\
               <timer name='hypervclock' present='yes'/>\n\
             </clock>\n";
        let tpm = if caps.swtpm_available {
            "    <tpm model='tpm-crb'>\n\
               <backend type='emulator' version='2.0'/>\n\
             </tpm>\n"
        } else {
            notes.push(
                "swtpm not installed: TPM 2.0 omitted (required by Windows 11 installer).".into(),
            );
            ""
        };
        let vwin = match &spec.virtio_win_iso {
            Some(path) => format!(
                "    <disk type='file' device='cdrom'>\n\
                   <driver name='qemu' type='raw'/>\n\
                   <source file='{}'/>\n\
                   <target dev='sdb' bus='sata'/>\n\
                   <readonly/>\n\
                 </disk>\n",
                xml_escape(&path.to_string_lossy())
            ),
            None => String::new(),
        };
        (features, clock, tpm, vwin)
    } else {
        (
            "  <features>\n    <acpi/>\n    <apic/>\n  </features>\n",
            "  <clock offset='utc'>\n\
               <timer name='rtc' tickpolicy='catchup'/>\n\
               <timer name='pit' tickpolicy='delay'/>\n\
               <timer name='hpet' present='no'/>\n\
             </clock>\n",
            "",
            String::new(),
        )
    };

    // Automatic Windows install: boot the (empty) disk first so the installer ISO only boots
    // once, and fall back to SATA + e1000e when Windows Setup has no VirtIO drivers.
    let auto_edition = if spec.os == GuestOs::Windows11 {
        spec.auto_install
    } else {
        None
    };
    let sata_fallback = auto_edition.is_some() && spec.virtio_win_iso.is_none();
    if sata_fallback {
        notes.push(
            "No virtio-win ISO for automatic install: disk uses SATA and network uses Intel \
             e1000e (slower than VirtIO)."
                .into(),
        );
    }
    let (disk_boot, iso_boot) = if auto_edition.is_some() {
        (1, 2)
    } else {
        (2, 1)
    };
    let (disk_driver_extra, disk_target) = if sata_fallback {
        ("", "<target dev='sdc' bus='sata'/>")
    } else {
        (" iothread='1'", "<target dev='vda' bus='virtio'/>")
    };
    let interface_model_xml = if sata_fallback {
        "      <model type='e1000e'/>\n".to_string()
    } else {
        format!(
            "      <model type='virtio'/>\n      <driver name='vhost' queues='{net_queues}'/>\n"
        )
    };
    let auto_install_xml = auto_edition
        .map(|edition| {
            format!(
                "    {}\n",
                auto_install_element_xml(&AutoInstallInfo {
                    state: AutoInstallState::Pending,
                    edition,
                    media: None,
                })
            )
        })
        .unwrap_or_default();

    // Embed fallback notes inside <metadata> so the VM details panel displays them cleanly.
    let metadata_xml = if notes.is_empty() && auto_install_xml.is_empty() {
        String::new()
    } else if notes.is_empty() {
        format!("  <metadata>\n{auto_install_xml}  </metadata>\n")
    } else {
        let mut items = String::new();
        for note in &notes {
            items.push_str(&format!(
                "      <vmui:fallback-note>{}</vmui:fallback-note>\n",
                xml_escape(note)
            ));
        }
        format!(
            "  <metadata>\n\
               <vmui:meta xmlns:vmui='https://zaziki.dev/xmlns/vmui/1'>\n\
             {items}\
               </vmui:meta>\n\
             {auto_install_xml}\
             </metadata>\n"
        )
    };

    let iso_escaped = xml_escape(&spec.iso_path.to_string_lossy());
    let disk_escaped = xml_escape(&disk_path.to_string_lossy());
    let name_escaped = xml_escape(&spec.name);

    let xml = format!(
        "<domain type='{domain_type}'{qemu_ns}>\n\
           <name>{name_escaped}</name>\n\
         {metadata_xml}\
           <memory unit='MiB'>{mem_mib}</memory>\n\
           <currentMemory unit='MiB'>{mem_mib}</currentMemory>\n\
           <memoryBacking>\n\
             <source type='memfd'/>\n\
             <access mode='shared'/>\n\
           </memoryBacking>\n\
           <vcpu placement='static'>{vcpus}</vcpu>\n\
           <iothreads>1</iothreads>\n\
         {os_xml}\
         {features_xml}\
           <cpu mode='host-passthrough' check='none'/>\n\
         {clock_xml}\
           <devices>\n\
             <disk type='file' device='disk'>\n\
               <driver name='qemu' type='qcow2' cache='none' io='{io_mode}' discard='unmap'{disk_driver_extra}/>\n\
               <source file='{disk_escaped}'/>\n\
               {disk_target}\n\
               <boot order='{disk_boot}'/>\n\
             </disk>\n\
             <disk type='file' device='cdrom'>\n\
               <driver name='qemu' type='raw'/>\n\
               <source file='{iso_escaped}'/>\n\
               <target dev='sda' bus='sata'/>\n\
               <readonly/>\n\
               <boot order='{iso_boot}'/>\n\
             </disk>\n\
         {virtio_win_xml}\
             <interface type='network'>\n\
               <source network='default'/>\n\
         {interface_model_xml}\
             </interface>\n\
             <input type='tablet' bus='virtio'/>\n\
             <input type='keyboard' bus='virtio'/>\n\
             <channel type='qemu-vdagent'>\n\
               <source>\n\
                 <clipboard copypaste='yes'/>\n\
                 <mouse mode='client'/>\n\
               </source>\n\
               <target type='virtio' name='com.redhat.spice.0'/>\n\
             </channel>\n\
         {graphics_xml}\
         {video_xml}\
         {audio_xml}\
         {tpm_xml}\
             <memballoon model='virtio'/>\n\
             <rng model='virtio'><backend model='random'>/dev/urandom</backend></rng>\n\
           </devices>\n\
         {qemu_override_xml}\
         </domain>\n"
    );

    GeneratedVmXml {
        xml,
        fallback_notes: notes,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::model::GpuRenderNode;
    use crate::xml_patch::validate_xml_syntax;

    fn full_caps() -> HostCapabilities {
        HostCapabilities {
            kvm_available: true,
            host_cpus: 16,
            host_memory_mib: 65_536,
            uefi_available: true,
            secure_boot_available: true,
            secure_boot_keys_available: true,
            virtio_gpu_3d: true,
            virtio_gpu_blob: true,
            dbus_graphics: true,
            io_uring_supported: true,
            swtpm_available: true,
            virtiofsd_available: true,
            default_network_active: true,
            render_nodes: vec![GpuRenderNode {
                path: PathBuf::from("/dev/dri/renderD128"),
                vendor_name: "AMD GPU".into(),
                vendor_id: "0x1002".into(),
                driver_name: "amdgpu".into(),
                is_boot_vga: true,
            }],
            storage_dir: PathBuf::from("/var/lib/libvirt/images"),
            storage_is_btrfs: false,
            storage_btrfs_cow_enabled: false,
        }
    }

    #[test]
    fn linux_vm_defaults_and_venus_override() {
        let spec = CreateVmSpec {
            name: "vmui-test-linux".into(),
            os: GuestOs::Linux,
            iso_path: PathBuf::from("/isos/cachyos.iso"),
            virtio_win_iso: None,
            vcpus: 12, // should cap network queues at 8
            memory_mib: 4096,
            disk_size_gib: 40,
            storage_dir: PathBuf::from("/var/lib/libvirt/images"),
            enable_3d_accel: true,
            enable_venus_experimental: true,
            rendernode: Some("/dev/dri/renderD128".into()),
            start_immediately: true,
            auto_install: None,
        };
        let out = build_new_vm_xml(
            &spec,
            Path::new("/var/lib/libvirt/images/vmui-test-linux.qcow2"),
            &full_caps(),
        );
        validate_xml_syntax(&out.xml).expect("valid XML");
        assert!(out.fallback_notes.is_empty());
        assert!(out.xml.contains("io='io_uring'"));
        assert!(out.xml.contains("iothread='1'"));
        assert!(out.xml.contains("queues='8'"));
        assert!(out.xml.contains("blob='on'"));
        assert!(out.xml.contains("accel3d='yes'"));
        assert!(out.xml.contains("<source type='memfd'/>"));
        assert!(out.xml.contains("<qemu:override>"));
        assert!(out.xml.contains("name='venus'"));
        assert!(out.xml.contains("name='hostmem'"));
    }

    #[test]
    fn windows11_defaults_hyperv_tpm_secure_boot_no_3d() {
        let spec = CreateVmSpec {
            name: "vmui-test-win11".into(),
            os: GuestOs::Windows11,
            iso_path: PathBuf::from("/isos/Win11.iso"),
            virtio_win_iso: Some(PathBuf::from("/isos/virtio-win.iso")),
            vcpus: 4,
            memory_mib: 8192,
            disk_size_gib: 64,
            storage_dir: PathBuf::from("/var/lib/libvirt/images"),
            enable_3d_accel: false,
            enable_venus_experimental: false,
            rendernode: None,
            start_immediately: true,
            auto_install: None,
        };
        let out = build_new_vm_xml(
            &spec,
            Path::new("/var/lib/libvirt/images/vmui-test-win11.qcow2"),
            &full_caps(),
        );
        validate_xml_syntax(&out.xml).expect("valid XML");
        assert!(out.xml.contains("<hyperv mode='custom'>"));
        assert!(out.xml.contains("name='secure-boot'"));
        assert!(
            out.xml
                .contains("<feature enabled='yes' name='enrolled-keys'/>")
        );
        assert!(out.xml.contains("<tpm model='tpm-crb'>"));
        assert!(out.xml.contains("virtio-win.iso"));
        assert!(!out.xml.contains("accel3d='yes'"));
        assert!(
            out.fallback_notes
                .iter()
                .any(|n| n.contains("3D acceleration is disabled"))
        );
    }

    fn win_spec(virtio_win: bool) -> CreateVmSpec {
        CreateVmSpec {
            name: "vking-test-auto".into(),
            os: GuestOs::Windows11,
            iso_path: PathBuf::from("/isos/Win11.iso"),
            virtio_win_iso: virtio_win.then(|| PathBuf::from("/isos/virtio-win.iso")),
            vcpus: 4,
            memory_mib: 8192,
            disk_size_gib: 64,
            storage_dir: PathBuf::from("/var/lib/libvirt/images"),
            enable_3d_accel: false,
            enable_venus_experimental: false,
            rendernode: None,
            start_immediately: true,
            auto_install: Some(crate::win_unattend::WindowsEdition::Pro),
        }
    }

    #[test]
    fn windows11_without_enrolled_keys_still_gets_secure_boot_firmware() {
        // Arch's edk2-ovmf ships Secure Boot firmware but no variant with Microsoft's keys;
        // asking libvirt for enrolled keys there fails with "Unable to find 'efi' firmware".
        let caps = HostCapabilities {
            secure_boot_keys_available: false,
            ..full_caps()
        };
        let out = build_new_vm_xml(
            &win_spec(true),
            Path::new("/var/lib/libvirt/images/vking-test-auto.qcow2"),
            &caps,
        );
        validate_xml_syntax(&out.xml).expect("valid XML");
        assert!(
            out.xml
                .contains("<feature enabled='yes' name='secure-boot'/>")
        );
        assert!(!out.xml.contains("enrolled-keys"));
        assert!(
            out.fallback_notes
                .iter()
                .any(|n| n.contains("Microsoft Secure Boot keys"))
        );
    }

    /// `(target dev, bus, boot order)` of every `<disk>` in document order.
    fn disk_layout(xml: &str) -> Vec<(String, String, Option<String>)> {
        let doc = roxmltree::Document::parse(xml).unwrap();
        doc.descendants()
            .filter(|n| n.has_tag_name("disk"))
            .map(|d| {
                let target = d.children().find(|c| c.has_tag_name("target")).unwrap();
                (
                    target.attribute("dev").unwrap().to_string(),
                    target.attribute("bus").unwrap().to_string(),
                    d.children()
                        .find(|c| c.has_tag_name("boot"))
                        .and_then(|b| b.attribute("order"))
                        .map(str::to_string),
                )
            })
            .collect()
    }

    #[test]
    fn windows_auto_install_with_virtio_win() {
        let out = build_new_vm_xml(
            &win_spec(true),
            Path::new("/var/lib/libvirt/images/vking-test-auto.qcow2"),
            &full_caps(),
        );
        validate_xml_syntax(&out.xml).expect("valid XML");
        assert!(out.xml.contains("state='pending'"));
        assert!(out.xml.contains("edition='pro'"));
        assert!(out.xml.contains("iothread='1'"));
        assert_eq!(
            disk_layout(&out.xml),
            [
                ("vda".into(), "virtio".into(), Some("1".into())),
                ("sda".into(), "sata".into(), Some("2".into())),
                ("sdb".into(), "sata".into(), None),
            ]
        );
        let info = crate::auto_install::parse_auto_install(&out.xml).expect("metadata");
        assert_eq!(info.state, crate::auto_install::AutoInstallState::Pending);
        assert_eq!(info.edition, crate::win_unattend::WindowsEdition::Pro);
        assert!(info.media.is_none());
        // vmui fallback notes still parse next to the auto-install element.
        assert!(
            crate::libvirt::parse::parse_domain_meta(&out.xml)
                .fallback_notes
                .iter()
                .any(|n| n.contains("3D acceleration is disabled"))
        );
    }

    #[test]
    fn windows_auto_install_without_virtio_win_falls_back_to_sata() {
        let out = build_new_vm_xml(
            &win_spec(false),
            Path::new("/var/lib/libvirt/images/vking-test-auto.qcow2"),
            &full_caps(),
        );
        validate_xml_syntax(&out.xml).expect("valid XML");
        assert_eq!(
            disk_layout(&out.xml),
            [
                ("sdc".into(), "sata".into(), Some("1".into())),
                ("sda".into(), "sata".into(), Some("2".into())),
            ]
        );
        assert!(!out.xml.contains("iothread="));
        assert!(out.xml.contains("<model type='e1000e'/>"));
        assert!(!out.xml.contains("queues="));
        assert!(out.fallback_notes.iter().any(|n| n
            == "No virtio-win ISO for automatic install: disk uses SATA and network uses Intel e1000e (slower than VirtIO)."));
    }

    #[test]
    fn manual_windows_keeps_installer_first_and_no_metadata() {
        let mut spec = win_spec(false);
        spec.auto_install = None;
        let out = build_new_vm_xml(
            &spec,
            Path::new("/var/lib/libvirt/images/vking-test-auto.qcow2"),
            &full_caps(),
        );
        assert_eq!(
            disk_layout(&out.xml),
            [
                ("vda".into(), "virtio".into(), Some("2".into())),
                ("sda".into(), "sata".into(), Some("1".into())),
            ]
        );
        assert!(crate::auto_install::parse_auto_install(&out.xml).is_none());
    }

    #[test]
    fn nvidia_proprietary_only_falls_back_explicitly_to_dbus_2d_shm() {
        let mut caps = full_caps();
        caps.render_nodes = vec![GpuRenderNode {
            path: PathBuf::from("/dev/dri/renderD128"),
            vendor_name: "NVIDIA GPU".into(),
            vendor_id: "0x10de".into(),
            driver_name: "nvidia".into(),
            is_boot_vga: true,
        }];
        caps.virtio_gpu_3d = false;

        let spec = CreateVmSpec {
            name: "vmui-test-nvidia".into(),
            os: GuestOs::Linux,
            iso_path: PathBuf::from("/isos/ubuntu.iso"),
            virtio_win_iso: None,
            vcpus: 4,
            memory_mib: 4096,
            disk_size_gib: 40,
            storage_dir: PathBuf::from("/var/lib/libvirt/images"),
            enable_3d_accel: false,
            enable_venus_experimental: false,
            rendernode: None,
            start_immediately: true,
            auto_install: None,
        };
        let out = build_new_vm_xml(
            &spec,
            Path::new("/var/lib/libvirt/images/vmui-test-nvidia.qcow2"),
            &caps,
        );
        validate_xml_syntax(&out.xml).expect("valid XML");
        assert!(out.xml.contains("<graphics type='dbus' p2p='yes'>"));
        assert!(!out.xml.contains("<gl "));
        assert!(!out.xml.contains("accel3d='yes'"));
        assert!(!out.xml.contains("blob='on'"));
        assert!(
            out.fallback_notes
                .iter()
                .any(|n| n.contains("proprietary NVIDIA driver"))
        );
    }

    #[test]
    fn dual_gpu_auto_prefers_mesa_render_node_over_nvidia() {
        let mut caps = full_caps();
        caps.render_nodes = vec![
            GpuRenderNode {
                path: PathBuf::from("/dev/dri/renderD128"),
                vendor_name: "NVIDIA GPU".into(),
                vendor_id: "0x10de".into(),
                driver_name: "nvidia".into(),
                is_boot_vga: true,
            },
            GpuRenderNode {
                path: PathBuf::from("/dev/dri/renderD129"),
                vendor_name: "Intel GPU".into(),
                vendor_id: "0x8086".into(),
                driver_name: "xe".into(),
                is_boot_vga: false,
            },
        ];

        let spec = CreateVmSpec {
            name: "vmui-test-dual".into(),
            os: GuestOs::Linux,
            iso_path: PathBuf::from("/isos/cachyos.iso"),
            virtio_win_iso: None,
            vcpus: 4,
            memory_mib: 4096,
            disk_size_gib: 40,
            storage_dir: PathBuf::from("/var/lib/libvirt/images"),
            enable_3d_accel: true,
            enable_venus_experimental: false,
            rendernode: None,
            start_immediately: true,
            auto_install: None,
        };
        let out = build_new_vm_xml(
            &spec,
            Path::new("/var/lib/libvirt/images/vmui-test-dual.qcow2"),
            &caps,
        );
        validate_xml_syntax(&out.xml).expect("valid XML");
        assert!(out.xml.contains("rendernode='/dev/dri/renderD129'"));
        assert!(out.xml.contains("accel3d='yes'"));
        assert!(out.fallback_notes.is_empty());
    }

    #[test]
    fn dual_mesa_gpu_auto_prefers_primary_boot_vga() {
        let mut caps = full_caps();
        caps.render_nodes = vec![
            GpuRenderNode {
                path: PathBuf::from("/dev/dri/renderD128"),
                vendor_name: "AMD GPU".into(),
                vendor_id: "0x1002".into(),
                driver_name: "amdgpu".into(),
                is_boot_vga: false,
            },
            GpuRenderNode {
                path: PathBuf::from("/dev/dri/renderD129"),
                vendor_name: "AMD GPU".into(),
                vendor_id: "0x1002".into(),
                driver_name: "amdgpu".into(),
                is_boot_vga: true,
            },
        ];
        assert_eq!(
            caps.preferred_gl_render_node()
                .map(|n| n.path.to_string_lossy().to_string())
                .as_deref(),
            Some("/dev/dri/renderD129")
        );
    }
}
