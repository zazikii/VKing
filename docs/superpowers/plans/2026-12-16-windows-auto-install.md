# Windows 11 Automatic Install Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Windows 11 VMs created in VKing install unattended with a local account whose username/password are typed into a VKing popup on first Start.

**Architecture:** `vmui-core` generates `autounattend.xml`, packs it into a single-file ISO 9660 + Joliet image in Rust, uploads it into the VM's libvirt storage pool and attaches it as a CD-ROM. Install progress is a small state machine stored in domain metadata (`<vking:auto-install>`); a pure function over successive VM lists decides when to mark "installing", press Enter at the boot prompt, and clean up. The GTK app adds a wizard switch, an account dialog, and wires the state machine into the existing event loop.

**Tech Stack:** Rust 2024 workspace (`vmui-core`, `vmui-app`), `virt` 0.5 (libvirt), `roxmltree`, GTK 4.

**Spec:** `docs/superpowers/specs/2026-12-16-windows-auto-install-design.md`

## Global Constraints

- No runtime shelling out (no `xorriso`/`virsh`/`genisoimage`); tests may call tools only when present and must skip otherwise.
- The password must never appear in `tracing` output, settings, errors, or `Debug` output (`WindowsAccount` gets a manual `Debug` that redacts it).
- The answer-file volume is created with mode `0600` and deleted on cleanup; if `define` fails after upload, delete the volume before returning the error.
- Metadata namespace: `https://zaziki.dev/xmlns/vking/auto-install/1`, prefix `vking`, element `auto-install`, attributes `state` (`pending|ready|installing`), `edition` (`home|pro|education`), `media` (absolute path, only from `ready` on).
- Every fallback becomes a `<vmui:fallback-note>`.
- CI gates: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (uses `test:///default`, no real KVM).
- Shell: `export PATH=$HOME/.cargo/bin:$PATH` before cargo commands on this machine.

## Review Focus

1. Username/password containing `& < > ' "` or non-ASCII (`Jürgen`, `pässwört€`) — must be XML-escaped and survive verbatim (Task 2 test `account_values_are_escaped_and_preserved`).
2. VM names that are bad Windows computer names (`win11.pro_test`, 20+ chars, `12345`, same as username) — must yield a valid ≤15-char name (Task 2 test `computer_name_edge_cases`).
3. Host `LANG` unset, `C.UTF-8`, `POSIX`, `de_DE@euro` — en-US / en-US / en-US / de-DE (Task 2 test `locale_from_env_variants`).
4. First start fails (ISO permission denied), user clicks the recovery button — state must stay `ready` (no cleanup), keys are sent on the later live start (Task 3 test `failed_first_start_keeps_ready_then_live_start_sends_keys`).
5. VKing launched while a `ready`/`installing` VM is already running — mark installing without key presses; clean up when it later shuts off (Task 3 test `vking_restart_never_sends_keys`).

---

### Task 1: ISO 9660 + Joliet single-file image writer

**Files:**
- Create: `crates/core/src/iso9660.rs`
- Modify: `crates/core/src/lib.rs` (add `pub mod iso9660;`)

**Interfaces:**
- Produces: `pub fn build_single_file_iso(volume_id: &str, file_name: &str, data: &[u8]) -> Vec<u8>`; `pub fn read_volume_id<R: std::io::Read + std::io::Seek>(reader: &mut R) -> std::io::Result<String>`; `pub const SECTOR: usize = 2048;`

Layout (2048-byte sectors, all multi-byte numbers in ISO "both-endian" form where the standard says so):

| LBA | Content |
|---|---|
| 0–15 | zero system area |
| 16 | Primary Volume Descriptor (type 1, `CD001`, v1) |
| 17 | Joliet Supplementary VD (type 2, escape `%/E` at byte 88, identifiers UCS-2BE) |
| 18 | Terminator (type 255) |
| 19 / 20 | ISO L / M path table (one root entry) |
| 21 / 22 | Joliet L / M path table |
| 23 | ISO root directory (`.`, `..`, file `AUTOUNATTEND.XML;1` uppercased from `file_name`) |
| 24 | Joliet root directory (file name UCS-2BE, as given, no `;1`) |
| 25… | file data (shared by both trees), padded to a sector |

Volume id: ISO d-chars (uppercase A–Z, 0–9, `_`), max 32, space-padded; Joliet: max 16 UCS-2 chars. Dates: 17-byte "unset" form (`"0000000000000000"` + tz 0) in descriptors, zeroed 7-byte dates in records. Logical block size 2048, set size 1, sequence 1, file structure version 1.

- [ ] **Step 1: Write failing tests** in `iso9660.rs` `#[cfg(test)] mod tests` with a test-only reader `fn find_root_file(iso: &[u8], joliet: bool) -> Option<(String, Vec<u8>)>` that follows the descriptor's root record (PVD at LBA 16 or SVD at 17):
  - `iso_round_trips_file_in_both_trees`: `build_single_file_iso("AUTOUNATTEND", "autounattend.xml", b"<x/>")` → `iso.len() % 2048 == 0`, `iso.len() == 26 * 2048`, ISO tree yields `("AUTOUNATTEND.XML;1", b"<x/>")`, Joliet tree yields `("autounattend.xml", b"<x/>")`.
  - `multi_sector_file_is_contiguous`: 5000-byte payload → `iso.len() == 28 * 2048`, both trees return the exact 5000 bytes.
  - `read_volume_id_trims_padding`: `read_volume_id(&mut Cursor::new(&iso)) == "AUTOUNATTEND"`; and for a hand-built 18-sector buffer whose PVD id is `CCCOMA_X64FRE_DE-DE_DV9` it returns that string.
  - `rejects_non_iso`: `read_volume_id` on 40 KiB of zeros → `Err(kind == InvalidData)`.
- [ ] **Step 2:** `cargo test -p vmui-core iso9660` → FAIL (module empty / functions missing).
- [ ] **Step 3:** Implement both functions per the layout table. `read_volume_id` seeks to `16*2048`, checks `[1u8, b'C', b'D', b'0', b'0', b'1']`, returns bytes 40..72 trimmed of trailing spaces.
- [ ] **Step 4:** `cargo test -p vmui-core iso9660` → PASS.
- [ ] **Step 5: Manual cross-check with a real ISO reader (local only).** Add `#[test] #[ignore] fn dump_sample_iso()` writing to `std::env::var("VKING_ISO_OUT")`. Run `VKING_ISO_OUT=/tmp/claude-1000/s/713756286443/scratchpad/t.iso cargo test -p vmui-core dump_sample_iso -- --ignored` then `xorriso -indev <that path> -find / -exec lsdl --` and `xorriso -osirrox on -indev <path> -extract /autounattend.xml <out>`. Expected: Joliet name `autounattend.xml` listed, extracted bytes equal the payload, no `SORRY`/`FAILURE` lines.
- [ ] **Step 6: Commit** `git add crates/core/src/iso9660.rs crates/core/src/lib.rs && git commit -m "core: single-file ISO 9660 + Joliet writer for answer-file media"`

### Task 2: Answer file generator

**Files:**
- Create: `crates/core/src/win_unattend.rs`
- Modify: `crates/core/src/lib.rs` (`pub mod win_unattend;`)

**Interfaces:**
- Consumes: `crate::libvirt::parse::xml_escape(&str) -> String`.
- Produces:
  - `pub enum WindowsEdition { Home, Pro, Education }` (`Copy, Eq, Debug`), `pub const ALL: [WindowsEdition; 3]`, methods `key()` → `"home"|"pro"|"education"`, `from_key(&str) -> Option<Self>`, `label()` → `"Home"|"Pro"|"Education"`, `image_name()` → `"Windows 11 Home"|"Windows 11 Pro"|"Windows 11 Education"`, `generic_install_key()` → Home `YTMG3-N6DKC-DKB77-7M9GH-8HVX7`, Pro `VK7JG-NPHTM-C97JM-9MPGT-3V66T`, Education `YNMGQ-8RYV3-4PGQ3-C8XTP-7CFBY`.
  - `pub struct WindowsAccount { pub username: String, pub password: String }` with manual `Debug` printing `password: "<redacted>"`.
  - `pub fn validate_account(username: &str, password: &str, confirm: &str) -> Result<WindowsAccount, String>` (username trimmed; rules from the spec's "Left to the builder"; errors are short UI sentences, e.g. `"Passwords do not match."`).
  - `pub fn derive_computer_name(vm_name: &str, username: &str) -> String`.
  - `pub fn locale_from_env_value(value: &str) -> Option<String>`; `pub fn host_locale() -> String` (first non-empty of `LC_ALL`, `LANG`; fallback `"en-US"`).
  - `pub fn windows_time_zone_for_iana(iana: &str) -> Option<&'static str>`; `pub fn host_windows_time_zone() -> &'static str` (`TZ` env, else `/etc/localtime` symlink target after `zoneinfo/`; fallback `"UTC"`).
  - `pub fn language_from_volume_id(label: &str) -> Option<String>` (split on `_` and `.`, first token `xx-yy` of two 2-letter ASCII halves → `"xx-YY"`).
  - `pub struct UnattendConfig { pub edition: WindowsEdition, pub account: WindowsAccount, pub computer_name: String, pub ui_language: String, pub locale: String, pub time_zone: String, pub virtio_drivers: bool }`
  - `pub fn build_autounattend_xml(cfg: &UnattendConfig) -> String`

Time-zone table (IANA → Windows), extend freely: `UTC, Etc/UTC, Etc/GMT, Universal`→`UTC`; `Europe/London, Europe/Dublin, Europe/Lisbon`→`GMT Standard Time`; `Europe/Berlin, Amsterdam, Vienna, Zurich, Rome, Stockholm, Oslo, Luxembourg`→`W. Europe Standard Time`; `Europe/Paris, Brussels, Copenhagen, Madrid`→`Romance Standard Time`; `Europe/Prague, Budapest, Bratislava, Ljubljana, Belgrade`→`Central Europe Standard Time`; `Europe/Warsaw, Zagreb, Sarajevo, Skopje`→`Central European Standard Time`; `Europe/Athens, Bucharest`→`GTB Standard Time`; `Europe/Helsinki, Kyiv, Kiev, Riga, Tallinn, Vilnius, Sofia`→`FLE Standard Time`; `Europe/Istanbul`→`Turkey Standard Time`; `Europe/Moscow`→`Russian Standard Time`; `America/New_York, Detroit, Toronto`→`Eastern Standard Time`; `America/Chicago, Winnipeg`→`Central Standard Time`; `America/Denver, Edmonton`→`Mountain Standard Time`; `America/Phoenix`→`US Mountain Standard Time`; `America/Los_Angeles, Vancouver`→`Pacific Standard Time`; `America/Anchorage`→`Alaskan Standard Time`; `Pacific/Honolulu`→`Hawaiian Standard Time`; `America/Sao_Paulo`→`E. South America Standard Time`; `America/Mexico_City`→`Central Standard Time (Mexico)`; `Asia/Tokyo`→`Tokyo Standard Time`; `Asia/Shanghai, Hong_Kong`→`China Standard Time`; `Asia/Singapore`→`Singapore Standard Time`; `Asia/Kolkata, Calcutta`→`India Standard Time`; `Asia/Dubai`→`Arabian Standard Time`; `Asia/Seoul`→`Korea Standard Time`; `Australia/Sydney, Melbourne`→`AUS Eastern Standard Time`; `Australia/Brisbane`→`E. Australia Standard Time`; `Australia/Perth`→`W. Australia Standard Time`; `Pacific/Auckland`→`New Zealand Standard Time`; `Africa/Johannesburg`→`South Africa Standard Time`.

Answer file (exact content; `{…}` are escaped values; every `<component>` carries `processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS"`, root has `xmlns="urn:schemas-microsoft-com:unattend" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State"`):

- **windowsPE**
  - `Microsoft-Windows-International-Core-WinPE`: `SetupUILanguage/UILanguage={ui_language}`, `InputLocale={locale}`, `SystemLocale={locale}`, `UILanguage={ui_language}`, `UserLocale={locale}`.
  - `Microsoft-Windows-PnpCustomizationsWinPE` (only if `virtio_drivers`): `DriverPaths/PathAndCredentials` (`wcm:action="add" wcm:keyValue="1".."15"`) for drive `D E F G H` × `viostor vioscsi NetKVM`: `{L}:\{drv}\w11\amd64`.
  - `Microsoft-Windows-Setup`:
    - `DiskConfiguration/Disk` (`DiskID 0`, `WillWipeDisk true`): create `1 EFI 300`, `2 MSR 16`, `3 Primary Extend=true`; modify `1 FAT32 Label System`, `2`, `3 NTFS Label Windows Letter C`.
    - `ImageInstall/OSImage`: `InstallTo DiskID 0 PartitionID 3`; `InstallFrom/MetaData Key=/IMAGE/NAME Value={image_name}`.
    - `UserData`: `ProductKey/Key={generic_install_key}`, `ProductKey/WillShowUI=OnError`, `AcceptEula=true`.
    - `RunSynchronous` orders 1–5: `reg add HKLM\SYSTEM\Setup\LabConfig /v {BypassTPMCheck|BypassSecureBootCheck|BypassRAMCheck|BypassStorageCheck|BypassCPUCheck} /t REG_DWORD /d 1 /f`.
- **specialize** — `Microsoft-Windows-Shell-Setup`: `ComputerName={computer_name}`, `TimeZone={time_zone}`.
- **oobeSystem**
  - `Microsoft-Windows-International-Core`: `InputLocale/SystemLocale/UserLocale={locale}`, `UILanguage={ui_language}`.
  - `Microsoft-Windows-Shell-Setup`:
    - `OOBE`: `HideEULAPage`, `HideOEMRegistrationScreen`, `HideOnlineAccountScreens`, `HideWirelessSetupInOOBE`, `HideLocalAccountScreen` all `true`, `ProtectYourPC 3`.
    - `UserAccounts/LocalAccounts/LocalAccount wcm:action="add"`: `Name` and `DisplayName={username}`, `Group=Administrators`, `Password/Value={password}`, `Password/PlainText=true`.
    - `FirstLogonCommands/SynchronousCommand` order 1 `net accounts /maxpwage:UNLIMITED`; order 2 `cmd /c for %d in (D E F G H I J) do @if exist %d:\virtio-win-guest-tools.exe start "" /wait %d:\virtio-win-guest-tools.exe /install /quiet /norestart`.

- [ ] **Step 1: Write failing tests:**
  - `edition_keys_round_trip`: every `ALL` entry: `from_key(e.key()) == Some(e)`; `from_key("ultimate") == None`.
  - `validate_account_rules`: `Ok` for (`"alex"`,`"pw"`,`"pw"`); `Err` for empty username, 21 chars, `"a/b"`, `"a@b"`, `"..."`, `"Administrator"` (any case), empty password, mismatch, 128-char password. `Ok(" alex ")` → username `"alex"`.
  - `account_debug_redacts_password`: `format!("{:?}", acc)` lacks the password and contains `<redacted>`.
  - `computer_name_edge_cases`: `("win11.pro_test","alex")`→`"WIN11-PRO-TEST"`; 25-char name → len 15; `("12345","alex")`→`"VKING-12345"`; `("___","alex")`→`"VKING-PC"`; `("alex","Alex")`→`"ALEX-PC"`. (Uppercase; strip leading/trailing `-`; truncate to 15.)
  - `locale_from_env_variants`: `de_DE.UTF-8`→`de-DE`; `en_GB`→`en-GB`; `de_DE@euro`→`de-DE`; `C.UTF-8`, `POSIX`, `C`, `""`→`None`.
  - `volume_label_language`: `CCCOMA_X64FRE_DE-DE_DV9`→`de-DE`; `26100.1.240331-1435.GE_RELEASE_CLIENTPRO_OEMRET_X64FRE_EN-GB`→`en-GB`; `ESD-ISO`→`None`.
  - `time_zone_lookup`: `Europe/Berlin`→`W. Europe Standard Time`; `America/New_York`→`Eastern Standard Time`; `Mars/Olympus`→`None`.
  - `answer_file_is_valid_xml_with_expected_values`: parse with `roxmltree`; assert passes `windowsPE`, `specialize`, `oobeSystem`; `/IMAGE/NAME` value `Windows 11 Pro`; key `VK7JG-…`; `HideOnlineAccountScreens` true; `Group` `Administrators`; 15 `PathAndCredentials` when `virtio_drivers`, 0 when not; 5 LabConfig commands.
  - `account_values_are_escaped_and_preserved`: username `Jürgen`, password `a&b<c>"d'e€`; parse XML, read `Password/Value` text == the raw password and `Name` == `Jürgen`.
- [ ] **Step 2:** `cargo test -p vmui-core win_unattend` → FAIL.
- [ ] **Step 3:** Implement the interfaces above.
- [ ] **Step 4:** `cargo test -p vmui-core win_unattend` → PASS.
- [ ] **Step 5: Commit** `git add crates/core/src/win_unattend.rs crates/core/src/lib.rs && git commit -m "core: Windows 11 autounattend.xml generator with local account"`

### Task 3: Auto-install metadata, XML patches and state transitions

**Files:**
- Create: `crates/core/src/auto_install.rs`
- Modify: `crates/core/src/lib.rs` (`pub mod auto_install;`), `crates/core/src/model.rs`, `crates/core/src/libvirt/parse.rs`, `crates/core/src/libvirt/worker.rs` (`summarize_domain` fills the new field), `crates/core/src/xml_patch.rs` (make `apply_splices` and `expand_line_range` `pub(crate)`), every `CreateVmSpec { … }` literal (add `auto_install: None`).

**Interfaces:**
- Consumes: `WindowsEdition` (Task 2), `xml_patch::{add_disk, remove_disk, apply_splices}`, `DiskDevice`.
- Produces:
  - `pub const AUTO_INSTALL_NS: &str = "https://zaziki.dev/xmlns/vking/auto-install/1";` `pub const AUTO_INSTALL_PREFIX: &str = "vking";`
  - `pub enum AutoInstallState { Pending, Ready, Installing }` with `as_str()`/`parse(&str) -> Option<Self>`.
  - `pub struct AutoInstallInfo { pub state: AutoInstallState, pub edition: WindowsEdition, pub media: Option<PathBuf> }` (`Clone, Debug, PartialEq, Eq`).
  - `pub fn auto_install_element_xml(info: &AutoInstallInfo) -> String` → `<vking:auto-install xmlns:vking='{NS}' state='…' edition='…'[ media='…']/>` (for embedding in domain XML).
  - `pub fn auto_install_bare_element_xml(info: &AutoInstallInfo) -> String` → `<auto-install state='…' edition='…'[ media='…']/>` (for `set_metadata_element`; libvirt adds prefix and namespace).
  - `pub fn parse_auto_install(xml: &str) -> Option<AutoInstallInfo>` and `pub(crate) fn parse_auto_install_in(metadata: roxmltree::Node) -> Option<AutoInstallInfo>` (match on namespace URI + local name, not prefix).
  - `pub fn set_auto_install_in_xml(xml: &str, info: Option<&AutoInstallInfo>) -> CoreResult<String>` (replace / remove / insert into existing `<metadata>` / create `<metadata>` right after `</name>`).
  - `pub fn attach_answer_media(xml: &str, iso_path: &Path) -> CoreResult<String>` (first unused `sd[a-z]` target, `device='cdrom' bus='sata'`, readonly, no boot order).
  - `pub fn detach_answer_media(xml: &str, iso_path: &Path) -> CoreResult<String>` (no-op `Ok(xml)` when absent).
  - `pub enum AutoInstallAction { MarkInstalling { uuid: String, send_boot_keys: bool }, Finish { uuid: String } }` (`Debug, PartialEq, Eq`).
  - `pub fn plan_auto_install_actions(prev: Option<&[VmSummary]>, next: &[VmSummary]) -> Vec<AutoInstallAction>`: `Ready` + `state.is_active()` → `MarkInstalling { send_boot_keys: prev.is_some() && prev VM exists && !prev VM state.is_active() }`; `Installing` + `state == VmState::ShutOff` → `Finish`. Nothing else.
  - `model.rs`: `CreateVmSpec.auto_install: Option<WindowsEdition>`; `VmSummary.auto_install: Option<AutoInstallInfo>`; `ParsedDomainMeta.auto_install` filled by `parse_domain_meta`.

- [ ] **Step 1: Write failing tests** (in `auto_install.rs`), using a minimal domain XML fixture that also contains a `<vmui:meta>` with one fallback note and two SATA cdroms `sda`/`sdb`:
  - `element_round_trip`: build element for `Ready/Pro/media "/var/lib/libvirt/images/it's win.iso"`, insert with `set_auto_install_in_xml`, `parse_auto_install` returns the same info; `validate_xml_syntax` ok.
  - `set_replaces_and_removes_without_touching_other_metadata`: Pending → Installing replaces (exactly one `auto-install` element); `None` removes it; fallback note text still present byte-for-byte; XML without `<metadata>` gets one.
  - `attach_picks_free_sata_target_and_escapes_path`: result contains `<target dev='sdc' bus='sata'/>`, `<readonly/>`, escaped `it&apos;s` path; `detach_answer_media` with same path returns XML equal to the input; detach with unknown path returns input unchanged.
  - `plan_rules`: build `VmSummary` values via a test helper `vm(uuid, state, Option<AutoInstallState>)`:
    - `failed_first_start_keeps_ready_then_live_start_sends_keys`: prev `ShutOff/Ready`, next `ShutOff/Ready` → `[]`; prev `ShutOff/Ready`, next `Running/Ready` → `[MarkInstalling{send_boot_keys: true}]`.
    - `vking_restart_never_sends_keys`: prev `None`, next `Running/Ready` → `[MarkInstalling{send_boot_keys: false}]`; prev `None`, next `ShutOff/Installing` → `[Finish]`.
    - `pending_and_saved_do_nothing`: `Running/Pending`, `Saved/Installing`, `Paused/Installing` → `[]`.
- [ ] **Step 2:** `cargo test -p vmui-core auto_install` → FAIL.
- [ ] **Step 3:** Implement; add model fields and parse wiring; fix all struct literals.
- [ ] **Step 4:** `cargo test -p vmui-core` → all PASS (including existing `test:///default` tests).
- [ ] **Step 5: Commit** `git add -A crates/core && git commit -m "core: auto-install metadata state machine and answer-media XML patches"`

### Task 4: Domain XML for auto-install VMs

**Files:**
- Modify: `crates/core/src/vm_builder.rs`

**Interfaces:**
- Consumes: `CreateVmSpec.auto_install`, `auto_install_element_xml`.
- Produces: generated XML that Task 5's `prepare_auto_install` can read: main disk is the only `device='disk'`; installer ISO is the cdrom with `<boot order='2'/>`.

Rules when `spec.os == Windows11 && spec.auto_install.is_some()`: main disk `<boot order='1'/>`, installer ISO `<boot order='2'/>`; `<metadata>` always present and contains `auto_install_element_xml(Pending, edition, None)` next to `vmui:meta`. If additionally `virtio_win_iso.is_none()`: disk `<target dev='sdc' bus='sata'/>` with driver attrs minus `iothread`, interface `<model type='e1000e'/>` without the `<driver name='vhost' …/>` line, and note `"No virtio-win ISO for automatic install: disk uses SATA and network uses Intel e1000e (slower than VirtIO)."`. Manual Windows and Linux output unchanged.

- [ ] **Step 1: Write failing tests:**
  - `windows_auto_install_with_virtio_win`: contains `state='pending'`, `edition='pro'`, disk `bus='virtio'` + `iothread='1'`; the disk's `<boot order='1'/>` precedes `</disk>` of `vda`; ISO has `order='2'`; `parse_auto_install` → Pending/Pro.
  - `windows_auto_install_without_virtio_win_falls_back_to_sata`: `bus='sata'` for `sdc`, no `iothread=`, `type='e1000e'`, no `queues=`, fallback note present; `validate_xml_syntax` ok.
  - Existing `windows11_defaults_hyperv_tpm_secure_boot_no_3d` keeps passing with `auto_install: None` (ISO still `order='1'`).
- [ ] **Step 2:** `cargo test -p vmui-core vm_builder` → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** `cargo test -p vmui-core vm_builder` → PASS.
- [ ] **Step 5: Commit** `git add crates/core/src/vm_builder.rs && git commit -m "core: boot order, SATA fallback and metadata for auto-install VMs"`

### Task 5: Backend operations and install orchestration

**Files:**
- Modify: `crates/core/src/backend.rs`, `crates/core/src/libvirt/worker.rs`, `crates/core/src/auto_install.rs`

**Interfaces:**
- Produces on `Backend`:
  - `fn upload_volume(&self, pool_dir: &Path, filename: &str, data: Vec<u8>) -> CoreResult<PathBuf>;` — `ensure_storage_pool`, `pick_unique_volume_name`, raw volume (`<format type='raw'/>`, capacity = `data.len()`, `<permissions><mode>0600</mode></permissions>`), `Stream::new(conn, 0)`, `vol.upload(&stream, 0, len, 0)`, send in 64 KiB chunks, `stream.finish()`; on any error after create, `vol.delete(0)`.
  - `fn delete_volume(&self, path: &Path) -> CoreResult<()>;` — not found → `Ok(())`.
  - `fn send_key(&self, uuid: &str, linux_keycodes: Vec<u32>) -> CoreResult<()>;` — `VIR_KEYCODE_SET_LINUX`, holdtime 60 ms.
  - `fn set_metadata_element(&self, uuid: &str, ns_uri: &str, ns_prefix: &str, element_xml: Option<String>) -> CoreResult<()>;` — `VIR_DOMAIN_METADATA_ELEMENT`, flags `AFFECT_CONFIG`, plus `AFFECT_LIVE` when `dom.is_active()`; emit a list refresh like other mutating commands. `element_xml` is the bare element from `auto_install_bare_element_xml` (no prefix, no `xmlns`; libvirt adds both).
- Produces in `auto_install.rs`:
  - `pub const KEY_ENTER: u32 = 28;` `pub const BOOT_KEY_WINDOW_SECS: u64 = 40;`
  - `pub fn prepare_auto_install(backend: &dyn Backend, uuid: &str, account: WindowsAccount) -> CoreResult<PathBuf>` — inactive XML; require `Pending`; VM name from `<name>`; pool dir = parent of the `device='disk'` source; installer ISO = cdrom with `boot order='2'`; `ui_language` = `language_from_volume_id(read_volume_id(file))` else `host_locale()`; `virtio_drivers` = main disk bus is `virtio`; build answer file → `build_single_file_iso("AUTOUNATTEND", "autounattend.xml", …)` → `upload_volume(pool_dir, "{name}-autounattend.iso", …)` → `attach_answer_media` + `set_auto_install_in_xml(Ready, media)` → `define_vm_xml(…, true)`; on define error delete the volume and return the error. Returns the media path.
  - `pub fn mark_installing(backend: &dyn Backend, uuid: &str) -> CoreResult<()>` — reads current info (inactive XML), sets `Installing` keeping edition/media via `set_metadata_element`.
  - `pub fn finish_auto_install(backend: &dyn Backend, uuid: &str) -> CoreResult<()>` — inactive XML; require `Installing`; `detach_answer_media` + `set_auto_install_in_xml(None)` → define; then `delete_volume(media)`; a delete failure returns `CoreError::Other("Could not delete the Windows answer-file disc at {path}. Delete it manually: it contains the account password.")`.
  - `pub fn send_boot_keypresses(backend: &dyn Backend, uuid: &str)` — sleep 2 s, then every 1 s until `BOOT_KEY_WINDOW_SECS` press `KEY_ENTER`; stop at first error (log at `debug`).

- [ ] **Step 1: Write failing tests** (`test:///default`, in `auto_install.rs` `mod libvirt_tests`):
  - `metadata_element_round_trip_on_test_driver`: on the default running domain `test`, `set_metadata_element(Some("<auto-install state='ready' edition='pro' media='/x.iso'/>"))` → `parse_auto_install(get_vm_xml(uuid, true))` is `Ready`; `mark_installing` → `Installing` with `media == "/x.iso"`; `set_metadata_element(None)` → `None`.
  - `delete_missing_volume_is_ok`: `delete_volume(Path::new("/nonexistent/vking.iso"))` → `Ok`.
  - `prepare_requires_pending`: on `test` (no metadata) → `Err`; message contains `"not waiting"`.
- [ ] **Step 2:** `cargo test -p vmui-core auto_install` → FAIL.
- [ ] **Step 3:** Implement worker commands (`UploadVolume`, `DeleteVolume`, `SendKey`, `SetMetadataElement`) mirroring `CreateQcow2Volume`, the trait methods, then the orchestration functions.
- [ ] **Step 4:** `cargo test -p vmui-core` → PASS. If the test driver rejects an API, assert on the error and note it in the test (do not silently skip).
- [ ] **Step 5: Commit** `git add -A crates/core && git commit -m "core: answer-media upload, key presses, metadata and install orchestration"`

### Task 6: App — wizard switch, account popup, state machine wiring

**Files:**
- Create: `crates/app/src/account_dialog.rs`
- Modify: `crates/app/src/main.rs` (`mod account_dialog;`), `crates/app/src/create_wizard.rs`, `crates/app/src/window.rs`

**Interfaces:**
- Consumes: Tasks 2/3/5 functions.
- Produces: `pub fn open_windows_account_dialog(parent: &impl IsA<Window>, vm_name: &str, on_ok: impl Fn(WindowsAccount) + 'static)`; wizard callback becomes `on_created: impl Fn(String, Option<String>, bool) + 'static` (third arg = needs account prompt).

Copy (exact):
- Wizard switch title `Install Windows automatically`; description `VKing asks for a username and password the first time you start the VM. Everything else installs on its own.`; edition label `Windows edition`; dropdown items from `WindowsEdition::ALL` labels, default `Pro`. Warning (visible when switch on and virtio-win empty): `Without a virtio-win ISO the disk uses SATA and the network card uses Intel e1000e. Both work, but are slower than VirtIO.`
- Review line: `Install:  Automatic — Windows 11 {label}, local account (asked on first start)` or `Install:  Manual`.
- Dialog title `Windows account`; heading `Set up the Windows account for '{vm}'`; fields `Username`, `Password`, `Confirm password` (`gtk4::PasswordEntry`, peek icon on); hint `Local administrator account. No Microsoft account needed.`; buttons `Cancel`, `Install Windows` (`primary-action`); validation errors from `validate_account` shown in an `error-banner` label.
- Details panel line (`info-banner`, inside `notes_box`): Pending `Automatic install: waiting for account — press Start to enter it.`; Ready `Automatic install: ready — Windows installs on next start.`; Installing `Automatic install: installing — the answer-file disc is removed when the VM shuts down.`

Wiring:
- Wizard: when `auto_install` is on, never start the VM in the worker; call `on_created(uuid, None, start_check.is_active())`.
- `window.rs`: a shared `begin_auto_install: Rc<dyn Fn(String)>` (select VM → open dialog → on OK spawn thread `prepare_auto_install` → on success call the existing `run_vm_action(|b, id| b.start_vm(id), true)` so permission-denied recovery keeps working; on error `show_error`). Start button: if the selected VM is shut off and `auto_install.state == Pending`, call it instead of starting. Wizard callback: if the bool is true, call it with the new uuid.
- Event loop `DomainListUpdated`: before replacing `vms`, `plan_auto_install_actions(prev, &vms)` with `prev = None` on the first list; keep `auto_install_inflight: HashSet<String>` in window state, skip uuids in flight. `MarkInstalling` → thread `mark_installing` then, if `send_boot_keys`, `send_boot_keypresses`; `Finish` → thread `finish_auto_install`, error → `show_error`. Remove the uuid from the set when the thread replies.

- [ ] **Step 1:** Implement `account_dialog.rs`, wizard and window changes.
- [ ] **Step 2:** `cargo clippy --workspace --all-targets -- -D warnings` → no warnings.
- [ ] **Step 3: Smoke run** `cargo run --bin vking -- --uri test:///default`: the window opens, the Create VM wizard shows the switch + edition dropdown when Windows 11 is selected, the warning toggles with the virtio-win field, review shows the Install line. Close the app. (Real install is verified by the user on KVM; see Task 7.)
- [ ] **Step 4: Commit** `git add -A crates/app && git commit -m "app: automatic Windows install switch, account popup and install state wiring"`

### Task 7: Docs and full verification

**Files:**
- Modify: `README.md` (row in "What VKing manages": `Windows auto-install` | `Windows 11 Home/Pro/Education, local account` | `Answer file + ISO built in Rust, uploaded via libvirt, account asked in a popup on first start, disc deleted after setup`), `docs/TROUBLESHOOTING.md` (section "Automatic Windows install": boot prompt keys, missing virtio-win fallback, language detection fallback, how to retry: delete VM disk/VM and recreate, the answer disc path and that it contains the password until first shut-off).

- [ ] **Step 1:** Update docs.
- [ ] **Step 2:** `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --release --bin vking` → all succeed.
- [ ] **Step 3: Commit** `git add README.md docs && git commit -m "docs: automatic Windows install"`
- [ ] **Step 4: Hand-off checklist for a real KVM host** (user runs): create a Windows 11 VM with a Microsoft ISO + virtio-win, Start → popup → enter account → installer boots without a key press → lands on the login screen → shut down → answer disc gone from the pool and from the VM's disks.
