# Troubleshooting

## VM gets no IP address (`autoconfiguration failed`)

On distros with **UFW** enabled by default (such as CachyOS or Ubuntu) or **firewalld** (Fedora / openSUSE), the host firewall can block DHCP (`67/68`), DNS (`53`), or NAT forwarding on libvirt's `virbr0` bridge.

### UFW (CachyOS / Arch / Ubuntu / Mint)

Allow only DHCP (`67/udp`), DNS (`53/udp`, `53/tcp`), and NAT forwarding on `virbr0` (do **not** use a blanket `ufw allow in on virbr0`, which exposes all host ports to VMs):

```bash
# If you previously ran a broad rule, remove it first:
sudo ufw --force delete allow in on virbr0 2>/dev/null || true
sudo ufw --force delete allow out on virbr0 2>/dev/null || true

# Allow only VM DHCP, DNS, and NAT routing on virbr0:
sudo ufw allow in on virbr0 to any port 67 proto udp comment "VKing libvirt DHCP"
sudo ufw allow in on virbr0 to any port 53 proto udp comment "VKing libvirt DNS"
sudo ufw allow in on virbr0 to any port 53 proto tcp comment "VKing libvirt DNS"
sudo ufw route allow in on virbr0 comment "VKing libvirt NAT out"
sudo ufw route allow out on virbr0 comment "VKing libvirt NAT in"
sudo ufw reload
sudo systemctl restart libvirtd
```

Then request a fresh DHCP lease inside the guest (or reboot the VM).

### firewalld (Fedora / RHEL / openSUSE)

```bash
sudo firewall-cmd --zone=libvirt --add-interface=virbr0 --permanent
sudo firewall-cmd --reload
sudo systemctl restart virtnetworkd || sudo systemctl restart libvirtd
```

### Quick diagnostic check

```bash
ip a show virbr0
ps aux | grep '[d]nsmasq'
cat /proc/sys/net/ipv4/ip_forward
sudo virsh net-info default
sudo virsh net-dhcp-leases default
```

Running `./update.sh --system` (or `./setup.sh`) configures all of these automatically.

---

## `egl: eglInitialize failed: EGL_NOT_INITIALIZED` on NVIDIA

The proprietary NVIDIA kernel driver (`nvidia`) fails QEMU's GBM/EGL render-node initialization under `qemu:///system`.

- **New VMs:** VKing detects `nvidia` automatically and uses **D-Bus P2P 2D shared memory** (or automatically binds to your AMD/Intel iGPU render node if you have a hybrid system).
- **Existing VMs:** Click the **Switch to 2D D-Bus SHM & Start** (or **Use AMD/Intel GPU & Start**) button directly on VKing's error banner, or toggle **3D Acceleration** off in **Edit → Display & 3D Acceleration**.

---

## `Could not open '/home/.../image.iso': Permission denied`

Libvirt runs QEMU as an unprivileged user (`libvirt-qemu` on Debian/Ubuntu, `qemu` on Fedora/openSUSE, or `nobody` by default on Arch/CachyOS) which cannot traverse `0700` home directories.

For security, VKing **never** modifies POSIX ACLs automatically on VM start, **never** opens up `$HOME` (which would expose other files in your home directory to every VM), and **never** grants ACLs to the shared `nobody` account.

**Recommended fix:** move the ISO into libvirt's image directory and point the VM's CD-ROM there:

```bash
sudo mv ~/Downloads/your-image.iso /var/lib/libvirt/images/
```

If a dedicated QEMU account (`libvirt-qemu` / `qemu`) is configured and your ISO is declared as read-only media (`cdrom` / `<readonly/>`) in a non-hidden folder outside a `0700` `$HOME`, VKing also offers an explicit read-only ACL button on the error banner (naming the exact file and account, persisting the grant in `~/.local/state/vking/acl-grants.tsv`, and revoking it if the VM is deleted — including after restart).

---

## Libvirt `default` storage pool missing

Fresh Arch/CachyOS and minimal Linux installs often lack a defined `default` storage pool. VKing auto-defines, builds, starts, and autostarts the `default` `dir` storage pool at `/var/lib/libvirt/images` via libvirt's native API the first time you create a VM.

---

## btrfs Copy-on-Write (CoW) on `/var/lib/libvirt/images`

VM disk images (`.qcow2`) on btrfs with CoW enabled suffer heavy random-write fragmentation.

- **Trade-off:** Disabling CoW (`sudo chattr +C /var/lib/libvirt/images`) makes VM disk I/O significantly faster and avoids fragmentation, but disables btrfs data checksums for newly created files inside that folder.
- VKing detects btrfs CoW in both `setup.sh` and the Create VM wizard and lets you decide before changing anything. Note that `chattr +C` only affects *newly created* files.

---

## VM disks on another drive

Pick the folder in step 2 of the Create VM wizard, or set the default in **Settings → Default VM disk storage directory**. VKing refuses a folder that would break the VM and says why. The usual reasons with a second drive:

- **QEMU can't enter it.** Under `qemu:///system` QEMU runs as its own account (`libvirt-qemu` or `qemu`). Desktops auto-mount drives under `/run/media/<user>` (or `/media/<user>` on Debian/Ubuntu), which only your account may enter, and a `0700` home folder keeps it out too. VKing never opens these folders for QEMU.
- **The drive is exFAT, FAT or NTFS** (also through `ntfs-3g` or `exfat-fuse`). These filesystems store no Linux file owners, so libvirt can't hand the disk file to QEMU's account and QEMU can't write to it. Use ext4, btrfs or xfs for VM disks.
- **Not enough free space.** The drive needs room for the full disk size, because the `.qcow2` file grows up to it and a full drive pauses the VM.

**Recommended setup:** a Linux filesystem mounted under `/mnt` through `/etc/fstab`, with a folder you own:

```bash
lsblk -f                                   # find the drive's UUID and filesystem
sudo mkdir -p /mnt/vms
echo 'UUID=<uuid> /mnt/vms ext4 defaults,nofail 0 2' | sudo tee -a /etc/fstab
sudo mount /mnt/vms
sudo chown "$USER": /mnt/vms
```

Then choose `/mnt/vms` in the wizard or in Settings. VKing creates a libvirt storage pool for it (`vking-vms`; another folder with the same name gets `vking-vms-2`), so libvirt can also delete the disks when you delete a VM. Reformatting an exFAT or NTFS drive to ext4 erases it, so copy its files off first.

---

## Permission denied connecting to `qemu:///system`

Never run `vking` as root. Add your regular user to the `libvirt` and `kvm` groups, then log out and back in (note: membership in the `libvirt` group is root-equivalent on the host):

```bash
sudo usermod -aG libvirt,kvm "$USER"
```

---

## Automatic Windows install

New Windows 11 VMs install unattended when **Install Windows automatically** is on in the Create VM wizard. On the first **Start**, VKing asks for the local account's username and password. It then builds an `autounattend.xml` answer file, packs it into a small ISO and uploads it into the VM disk's storage pool as `<vm-name>-autounattend.iso`. If the VM disk is on an exFAT, FAT or NTFS drive, the ISO goes into `/var/lib/libvirt/images` instead, because those drives can't keep it private. The ISO is attached as an extra CD-ROM, and the VM boots.

- **"Press any key to boot from CD or DVD":** VKing presses Enter for you, once per second for 40 seconds after a start it saw happen. If the prompt timed out anyway (for example, VKing was closed during that start), the VM stops in the UEFI shell: click into the VM screen, type `reset` and press Enter, then press any key when the prompt appears. Do not shut the VM down or force it off at that point: VKing treats the first shut-off after the install began as the end of setup and deletes the answer disc.
- **No virtio-win ISO:** Windows Setup has no VirtIO drivers, so the disk uses SATA and the network card uses Intel e1000e. Both work out of the box but are slower than VirtIO; the VM details show this as a fallback note. Pick a [virtio-win ISO](https://github.com/virtio-win/virtio-win-pkg-scripts) in the wizard to get VirtIO and the guest tools installed automatically.
- **Language:** the Windows display language comes from the installer ISO's volume label (e.g. `CCCOMA_X64FRE_DE-DE_DV9` → German). If the label has no language, VKing uses the host's `LC_ALL`/`LANG`, then `en-US`. Keyboard and region always follow the host locale; the time zone follows the host's.
- **The answer disc contains the account password** (in plain text, as Windows Setup requires) until the VM first shuts down after installing. VKing then detaches and deletes it. The file is created with mode `0600`, so only root and QEMU can read it. If VKing reports that it could not delete the disc, delete it yourself, e.g.:

```bash
sudo rm /var/lib/libvirt/images/<vm-name>-autounattend.iso
```

- **Retry from scratch:** delete the VM (including its disk) in VKing and create it again. Deleting the VM also deletes its answer disc; if VKing cannot, it keeps the VM and tells you the path to delete by hand. An install interrupted by a shut-off counts as finished: the answer disc is removed, and you can finish the setup by hand in the VM.
