# Windows 11 automatic install — design

Date: 2026-12-16 · Status: approved in conversation (popup lives in VKing)

## Intent

Creating a Windows 11 VM in VKing should end at the Windows login screen with no
setup clicks and no Microsoft account. The only input is a username and password,
typed into a VKing popup the first time the VM is started. Why: skip ~20 minutes
of Windows setup screens and the forced Microsoft-account flow.

## Goals

- "Install Windows automatically" switch (default **on**) and an edition dropdown
  (Home / **Pro** / Education) in the Windows 11 part of the Create VM wizard.
- On the VM's first Start, a modal **Windows account** popup: username, password,
  confirm. Cancel leaves the VM off; the popup shows again on the next Start.
- Fully unattended Windows Setup: wipe + partition disk 0 (UEFI/GPT), install the
  chosen edition with Microsoft's public generic install key (unactivated), skip
  every OOBE page, create the account as a local Administrator with no password
  expiry, computer name from the VM name, region/keyboard/time zone from the host,
  setup language from the ISO, virtio-win guest tools installed at first logon.
- VKing presses Enter at the UEFI "Press any key to boot from CD or DVD" prompt.
- The answer-file disc (contains the password) is detached and deleted the first
  time the VM is shut off after it booted with it.
- VM details show "Automatic install: waiting for account / ready / installing".

## Non-goals

- Popup inside the Windows guest; Windows 10; other editions than Home/Pro/Education.
- Auto-downloading virtio-win or Windows ISOs.
- Activating Windows or entering the user's own product key.
- Watching guest progress (no guest agent integration).

## Anti-goals

- The password must never be written to VKing's settings, logs, or `tracing` output,
  and must not stay on the host after install.
- No runtime shelling out (`xorriso`, `virsh`, `genisoimage`) — consistent with the
  project rule; the disc image is built in Rust and uploaded via libvirt.
- No silent downgrade: every fallback becomes a `<vmui:fallback-note>`.

## Constraints found in the code

- VM disks are VirtIO (`vda`). Windows Setup only sees them with virtio-win
  drivers (viostor). With a virtio-win ISO → drivers via
  `Microsoft-Windows-PnpCustomizationsWinPE` DriverPaths (viostor, vioscsi, NetKVM
  `\w11\amd64` on drive letters D–H). Without one → disk on SATA (no `iothread`),
  NIC `e1000e`, plus a fallback note.
- UEFI Windows media always prompts "Press any key…". Auto-install VMs get boot
  order disk=1, installer ISO=2; VKing sends Enter (`virDomainSendKey`, Linux
  keycode 28) once per second for ~40 s after the VM's first start.
- VKing runs unprivileged; files QEMU must read go through libvirt storage APIs.
  The answer-file ISO is uploaded with `virStorageVolCreateXML` +
  `virStorageVolUpload` (mode 0600) into the pool holding the VM disk.
- Guest reboots during Setup do not stop the domain, so "shut off" reliably means
  setup finished or the user stopped the VM. Windows copies the answer file to
  `C:\Windows\Panther` during the windowsPE pass (scrubbing passwords), so the
  disc is not needed after the first boot.

## Approaches considered

1. **Popup in VKing, answer file on an uploaded ISO (chosen).** Simple and
   reliable; the password lives briefly in a 0600 volume in the pool and is
   deleted on first shut-off.
2. Popup inside Windows (temporary admin, PowerShell form, account swap). Password
   never touches the host, but more guest-side moving parts that break with Windows
   updates. Rejected by the user.
3. Answer file on a FAT image attached as USB disk. Same flow as 1, but a FAT
   writer is more code than a single-file ISO 9660/Joliet writer, and a read-only
   CD-ROM is the conventional, well-tested place for `autounattend.xml`.

## State machine (metadata `<vking:auto-install>` in its own namespace)

```
pending  --(popup OK: build ISO, upload, attach cdrom)-->  ready
ready    --(VKing sees the VM go running)-->  installing   [+ send Enter keys if the
                                                            start was observed live]
installing --(VKing sees the VM shut off)--> (metadata removed, cdrom detached,
                                              volume deleted)
```

Metadata attributes: `state`, `edition`, `media` (volume path once ready). The
setup language is detected when the popup is confirmed (ISO volume label, e.g.
`CCCOMA_X64FRE_DE-DE_DV9`; Microsoft's Windows ISOs keep `sources/lang.ini` only
in UDF, so the label is the cheap reliable source), falling back to the host
locale. The Windows 11 hardware checks (TPM, Secure Boot, RAM, storage, CPU) are
always bypassed via LabConfig keys during setup, so older host CPUs and small
disks don't stop an unattended install.
`ready` exists so a failed first start (e.g. ISO permission error + recovery
button) does not trigger cleanup.

The transition logic is a pure function over previous/new VM lists in core, so it
is unit-tested without libvirt.

## Parts

- `core/src/iso9660.rs` — write a single-file ISO 9660 + Joliet image; read a
  volume label and a file by path (for language detection).
- `core/src/win_unattend.rs` — account validation, computer-name derivation, host
  locale/time-zone detection (IANA → Windows table, fallback UTC), ISO language
  detection (volume label `_xx-yy_`, fallback host locale, then en-US),
  `autounattend.xml` generation.
- `core/src/auto_install.rs` — metadata parse/patch, cdrom attach/detach XML
  patches, the state-transition function, `prepare` / `finish` orchestration over
  the `Backend` trait.
- `Backend` additions: `upload_volume`, `delete_volume`, `send_key`.
- `vm_builder.rs` — boot order, SATA/e1000e fallback, metadata for auto-install.
- App: wizard switch + edition dropdown + review line; `account_dialog.rs`; Start
  button routes `pending` VMs to the popup; list-update hook runs transitions,
  key presses and cleanup off the UI thread; details panel status line.
- Docs: README feature row, TROUBLESHOOTING section.

## Left to the builder (my calls)

- Username rules: 1–20 chars, none of `" / \ [ ] : ; | = , + * ? < > @`, not only
  dots/spaces, not a built-in name (Administrator, Guest, DefaultAccount,
  WDAGUtilityAccount, defaultuser0). Password required, ≤127 chars, must match.
- Computer name: VM name filtered to `[A-Za-z0-9-]`, ≤15 chars, not all digits,
  `VKING-PC` if empty; if it equals the username, truncate to 12 + `-PC`.
- Keys stop after 40 s; key presses are only sent for a start VKing observed
  live (not for a VM already running when VKing launched).
- If VKing was closed when the VM shut off, cleanup runs on the next launch.
- Known limit: a VM started outside VKing while `pending` boots into manual setup.
