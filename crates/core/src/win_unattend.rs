//! Windows 11 `autounattend.xml` generation for fully unattended installs with a local account.
//!
//! The answer file wipes disk 0, installs the chosen edition with Microsoft's public generic
//! install key (unactivated), skips every OOBE page, creates one local administrator account,
//! and installs the virtio-win guest tools at first logon.

use crate::libvirt::parse::xml_escape;

/// Windows 11 editions offered for automatic installs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowsEdition {
    Home,
    Pro,
    Education,
}

impl WindowsEdition {
    pub const ALL: [WindowsEdition; 3] = [Self::Home, Self::Pro, Self::Education];

    /// Stable identifier stored in domain metadata.
    pub fn key(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Pro => "pro",
            Self::Education => "education",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.key() == key)
    }

    /// Short label for the UI ("Pro").
    pub fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Pro => "Pro",
            Self::Education => "Education",
        }
    }

    /// `/IMAGE/NAME` of the edition inside `install.wim` / `install.esd`.
    pub fn image_name(self) -> &'static str {
        match self {
            Self::Home => "Windows 11 Home",
            Self::Pro => "Windows 11 Pro",
            Self::Education => "Windows 11 Education",
        }
    }

    /// Microsoft's public generic install key: selects the edition, does not activate it.
    pub fn generic_install_key(self) -> &'static str {
        match self {
            Self::Home => "YTMG3-N6DKC-DKB77-7M9GH-8HVX7",
            Self::Pro => "VK7JG-NPHTM-C97JM-9MPGT-3V66T",
            Self::Education => "YNMGQ-8RYV3-4PGQ3-C8XTP-7CFBY",
        }
    }
}

/// The local Windows account typed into VKing's first-start popup.
#[derive(Clone, PartialEq, Eq)]
pub struct WindowsAccount {
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for WindowsAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowsAccount")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

const MAX_USERNAME_CHARS: usize = 20;
const MAX_PASSWORD_CHARS: usize = 127;
const FORBIDDEN_USERNAME_CHARS: &str = "\"/\\[]:;|=,+*?<>@";
const RESERVED_USERNAMES: [&str; 5] = [
    "administrator",
    "guest",
    "defaultaccount",
    "wdagutilityaccount",
    "defaultuser0",
];

/// Validate popup input. Errors are short sentences shown directly in the dialog.
pub fn validate_account(
    username: &str,
    password: &str,
    confirm: &str,
) -> Result<WindowsAccount, String> {
    let username = username.trim();
    if username.is_empty() {
        return Err("Enter a username.".into());
    }
    if username.chars().count() > MAX_USERNAME_CHARS {
        return Err(format!(
            "Usernames can be at most {MAX_USERNAME_CHARS} characters."
        ));
    }
    if username
        .chars()
        .any(|c| c.is_control() || FORBIDDEN_USERNAME_CHARS.contains(c))
    {
        return Err(
            "Usernames cannot contain these characters: \" / \\ [ ] : ; | = , + * ? < > @".into(),
        );
    }
    if username.chars().all(|c| c == '.' || c == ' ') {
        return Err("Usernames cannot consist only of dots and spaces.".into());
    }
    if RESERVED_USERNAMES.contains(&username.to_lowercase().as_str()) {
        return Err(format!(
            "'{username}' is a built-in Windows account name. Choose another one."
        ));
    }
    if password.is_empty() {
        return Err("Enter a password.".into());
    }
    if password.chars().count() > MAX_PASSWORD_CHARS {
        return Err(format!(
            "Passwords can be at most {MAX_PASSWORD_CHARS} characters."
        ));
    }
    if password != confirm {
        return Err("Passwords do not match.".into());
    }
    Ok(WindowsAccount {
        username: username.to_string(),
        password: password.to_string(),
    })
}

const MAX_COMPUTER_NAME: usize = 15;

/// Derive a valid Windows computer name (≤15 chars, `A–Z 0–9 -`, not all digits, ≠ username).
pub fn derive_computer_name(vm_name: &str, username: &str) -> String {
    let mapped: String = vm_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '-'
            }
        })
        .collect();
    let mut name = mapped.trim_matches('-').to_string();
    if name.is_empty() {
        return "VKING-PC".into();
    }
    if name.chars().all(|c| c.is_ascii_digit()) {
        name = format!("VKING-{name}");
    }
    let mut name = truncate_name(&name, MAX_COMPUTER_NAME);
    if name.eq_ignore_ascii_case(username.trim()) {
        name = format!("{}-PC", truncate_name(&name, MAX_COMPUTER_NAME - 3));
    }
    name
}

fn truncate_name(name: &str, max: usize) -> String {
    name.chars()
        .take(max)
        .collect::<String>()
        .trim_end_matches('-')
        .to_string()
}

/// Convert a POSIX locale value (`de_DE.UTF-8`, `en_GB@euro`) to a Windows locale (`de-DE`).
pub fn locale_from_env_value(value: &str) -> Option<String> {
    let base = value.split(['.', '@']).next().unwrap_or("");
    let (lang, region) = base.split_once('_')?;
    let lang_ok = (2..=3).contains(&lang.len()) && lang.chars().all(|c| c.is_ascii_lowercase());
    let region_ok = region.len() == 2 && region.chars().all(|c| c.is_ascii_uppercase());
    (lang_ok && region_ok).then(|| format!("{lang}-{region}"))
}

/// Host locale from `LC_ALL` / `LANG`, falling back to `en-US`.
pub fn host_locale() -> String {
    ["LC_ALL", "LANG"]
        .iter()
        .filter_map(|var| std::env::var(var).ok())
        .find_map(|v| locale_from_env_value(&v))
        .unwrap_or_else(|| "en-US".to_string())
}

/// IANA → Windows time zone IDs for common zones. Unknown zones fall back to `UTC`.
const TIME_ZONES: &[(&str, &str)] = &[
    ("UTC", "UTC"),
    ("Etc/UTC", "UTC"),
    ("Etc/GMT", "UTC"),
    ("Universal", "UTC"),
    ("Europe/London", "GMT Standard Time"),
    ("Europe/Dublin", "GMT Standard Time"),
    ("Europe/Lisbon", "GMT Standard Time"),
    ("Europe/Berlin", "W. Europe Standard Time"),
    ("Europe/Amsterdam", "W. Europe Standard Time"),
    ("Europe/Vienna", "W. Europe Standard Time"),
    ("Europe/Zurich", "W. Europe Standard Time"),
    ("Europe/Rome", "W. Europe Standard Time"),
    ("Europe/Stockholm", "W. Europe Standard Time"),
    ("Europe/Oslo", "W. Europe Standard Time"),
    ("Europe/Luxembourg", "W. Europe Standard Time"),
    ("Europe/Paris", "Romance Standard Time"),
    ("Europe/Brussels", "Romance Standard Time"),
    ("Europe/Copenhagen", "Romance Standard Time"),
    ("Europe/Madrid", "Romance Standard Time"),
    ("Europe/Prague", "Central Europe Standard Time"),
    ("Europe/Budapest", "Central Europe Standard Time"),
    ("Europe/Bratislava", "Central Europe Standard Time"),
    ("Europe/Ljubljana", "Central Europe Standard Time"),
    ("Europe/Belgrade", "Central Europe Standard Time"),
    ("Europe/Warsaw", "Central European Standard Time"),
    ("Europe/Zagreb", "Central European Standard Time"),
    ("Europe/Sarajevo", "Central European Standard Time"),
    ("Europe/Skopje", "Central European Standard Time"),
    ("Europe/Athens", "GTB Standard Time"),
    ("Europe/Bucharest", "GTB Standard Time"),
    ("Europe/Helsinki", "FLE Standard Time"),
    ("Europe/Kyiv", "FLE Standard Time"),
    ("Europe/Kiev", "FLE Standard Time"),
    ("Europe/Riga", "FLE Standard Time"),
    ("Europe/Tallinn", "FLE Standard Time"),
    ("Europe/Vilnius", "FLE Standard Time"),
    ("Europe/Sofia", "FLE Standard Time"),
    ("Europe/Istanbul", "Turkey Standard Time"),
    ("Europe/Moscow", "Russian Standard Time"),
    ("America/New_York", "Eastern Standard Time"),
    ("America/Detroit", "Eastern Standard Time"),
    ("America/Toronto", "Eastern Standard Time"),
    ("America/Chicago", "Central Standard Time"),
    ("America/Winnipeg", "Central Standard Time"),
    ("America/Denver", "Mountain Standard Time"),
    ("America/Edmonton", "Mountain Standard Time"),
    ("America/Phoenix", "US Mountain Standard Time"),
    ("America/Los_Angeles", "Pacific Standard Time"),
    ("America/Vancouver", "Pacific Standard Time"),
    ("America/Anchorage", "Alaskan Standard Time"),
    ("Pacific/Honolulu", "Hawaiian Standard Time"),
    ("America/Sao_Paulo", "E. South America Standard Time"),
    ("America/Mexico_City", "Central Standard Time (Mexico)"),
    ("Asia/Tokyo", "Tokyo Standard Time"),
    ("Asia/Shanghai", "China Standard Time"),
    ("Asia/Hong_Kong", "China Standard Time"),
    ("Asia/Singapore", "Singapore Standard Time"),
    ("Asia/Kolkata", "India Standard Time"),
    ("Asia/Calcutta", "India Standard Time"),
    ("Asia/Dubai", "Arabian Standard Time"),
    ("Asia/Seoul", "Korea Standard Time"),
    ("Australia/Sydney", "AUS Eastern Standard Time"),
    ("Australia/Melbourne", "AUS Eastern Standard Time"),
    ("Australia/Brisbane", "E. Australia Standard Time"),
    ("Australia/Perth", "W. Australia Standard Time"),
    ("Pacific/Auckland", "New Zealand Standard Time"),
    ("Africa/Johannesburg", "South Africa Standard Time"),
];

/// Map an IANA time zone (`Europe/Berlin`) to its Windows time zone ID.
pub fn windows_time_zone_for_iana(iana: &str) -> Option<&'static str> {
    TIME_ZONES
        .iter()
        .find(|(zone, _)| *zone == iana)
        .map(|(_, windows)| *windows)
}

/// Host time zone (from `TZ` or `/etc/localtime`) as a Windows ID, falling back to `UTC`.
pub fn host_windows_time_zone() -> &'static str {
    let from_env = std::env::var("TZ")
        .ok()
        .map(|tz| tz.trim_start_matches(':').to_string());
    let from_link = || {
        std::fs::read_link("/etc/localtime")
            .ok()
            .and_then(|target| {
                let target = target.to_string_lossy().to_string();
                target
                    .split_once("zoneinfo/")
                    .map(|(_, zone)| zone.to_string())
            })
    };
    from_env
        .and_then(|tz| windows_time_zone_for_iana(&tz))
        .or_else(|| from_link().and_then(|tz| windows_time_zone_for_iana(&tz)))
        .unwrap_or("UTC")
}

/// Language tag embedded in a Windows ISO label (`CCCOMA_X64FRE_DE-DE_DV9` → `de-DE`).
pub fn language_from_volume_id(label: &str) -> Option<String> {
    label.split(['_', '.']).find_map(|token| {
        let (lang, region) = token.split_once('-')?;
        let ok = |s: &str| s.len() == 2 && s.chars().all(|c| c.is_ascii_alphabetic());
        (ok(lang) && ok(region)).then(|| {
            format!(
                "{}-{}",
                lang.to_ascii_lowercase(),
                region.to_ascii_uppercase()
            )
        })
    })
}

/// Everything the answer file needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnattendConfig {
    pub edition: WindowsEdition,
    pub account: WindowsAccount,
    pub computer_name: String,
    pub ui_language: String,
    pub locale: String,
    pub time_zone: String,
    pub virtio_drivers: bool,
}

const COMPONENT_ATTRS: &str = "processorArchitecture=\"amd64\" \
     publicKeyToken=\"31bf3856ad364e35\" language=\"neutral\" versionScope=\"nonSxS\"";

/// Windows 11 setup checks bypassed so older host CPUs or small disks never stop an
/// unattended install halfway (VKing already provides TPM 2.0 and Secure Boot when it can).
const LABCONFIG_BYPASSES: [&str; 5] = [
    "BypassTPMCheck",
    "BypassSecureBootCheck",
    "BypassRAMCheck",
    "BypassStorageCheck",
    "BypassCPUCheck",
];

const VIRTIO_DRIVE_LETTERS: [char; 5] = ['D', 'E', 'F', 'G', 'H'];
const VIRTIO_SETUP_DRIVERS: [&str; 3] = ["viostor", "vioscsi", "NetKVM"];

const GUEST_TOOLS_COMMAND: &str = "cmd /c for %d in (D E F G H I J) do @if exist \
     %d:\\virtio-win-guest-tools.exe start \"\" /wait %d:\\virtio-win-guest-tools.exe \
     /install /quiet /norestart";

fn component(name: &str, body: &str) -> String {
    format!("    <component name=\"{name}\" {COMPONENT_ATTRS}>\n{body}    </component>\n")
}

/// Render `autounattend.xml`.
pub fn build_autounattend_xml(cfg: &UnattendConfig) -> String {
    let ui = xml_escape(&cfg.ui_language);
    let loc = xml_escape(&cfg.locale);
    let user = xml_escape(&cfg.account.username);
    let password = xml_escape(&cfg.account.password);
    let computer = xml_escape(&cfg.computer_name);
    let time_zone = xml_escape(&cfg.time_zone);
    let image = xml_escape(cfg.edition.image_name());
    let key = cfg.edition.generic_install_key();

    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <unattend xmlns=\"urn:schemas-microsoft-com:unattend\" \
         xmlns:wcm=\"http://schemas.microsoft.com/WMIConfig/2002/State\">\n",
    );

    // ---- windowsPE: language, VirtIO drivers, disk layout, image, key, setup checks ----
    xml.push_str("  <settings pass=\"windowsPE\">\n");
    xml.push_str(&component(
        "Microsoft-Windows-International-Core-WinPE",
        &format!(
            "      <SetupUILanguage>\n        <UILanguage>{ui}</UILanguage>\n      </SetupUILanguage>\n\
             \x20     <InputLocale>{loc}</InputLocale>\n\
             \x20     <SystemLocale>{loc}</SystemLocale>\n\
             \x20     <UILanguage>{ui}</UILanguage>\n\
             \x20     <UserLocale>{loc}</UserLocale>\n"
        ),
    ));
    if cfg.virtio_drivers {
        let mut paths = String::from("      <DriverPaths>\n");
        let mut key_value = 0;
        for driver in VIRTIO_SETUP_DRIVERS {
            for letter in VIRTIO_DRIVE_LETTERS {
                key_value += 1;
                paths.push_str(&format!(
                    "        <PathAndCredentials wcm:action=\"add\" wcm:keyValue=\"{key_value}\">\n\
                     \x20         <Path>{letter}:\\{driver}\\w11\\amd64</Path>\n\
                     \x20       </PathAndCredentials>\n"
                ));
            }
        }
        paths.push_str("      </DriverPaths>\n");
        xml.push_str(&component(
            "Microsoft-Windows-PnpCustomizationsWinPE",
            &paths,
        ));
    }
    let mut run_sync = String::from("      <RunSynchronous>\n");
    for (i, bypass) in LABCONFIG_BYPASSES.iter().enumerate() {
        run_sync.push_str(&format!(
            "        <RunSynchronousCommand wcm:action=\"add\">\n\
             \x20         <Order>{}</Order>\n\
             \x20         <Path>reg add HKLM\\SYSTEM\\Setup\\LabConfig /v {bypass} /t REG_DWORD /d 1 /f</Path>\n\
             \x20       </RunSynchronousCommand>\n",
            i + 1
        ));
    }
    run_sync.push_str("      </RunSynchronous>\n");
    xml.push_str(&component(
        "Microsoft-Windows-Setup",
        &format!(
            "      <DiskConfiguration>\n\
             \x20       <Disk wcm:action=\"add\">\n\
             \x20         <DiskID>0</DiskID>\n\
             \x20         <WillWipeDisk>true</WillWipeDisk>\n\
             \x20         <CreatePartitions>\n\
             \x20           <CreatePartition wcm:action=\"add\"><Order>1</Order><Type>EFI</Type><Size>300</Size></CreatePartition>\n\
             \x20           <CreatePartition wcm:action=\"add\"><Order>2</Order><Type>MSR</Type><Size>16</Size></CreatePartition>\n\
             \x20           <CreatePartition wcm:action=\"add\"><Order>3</Order><Type>Primary</Type><Extend>true</Extend></CreatePartition>\n\
             \x20         </CreatePartitions>\n\
             \x20         <ModifyPartitions>\n\
             \x20           <ModifyPartition wcm:action=\"add\"><Order>1</Order><PartitionID>1</PartitionID><Label>System</Label><Format>FAT32</Format></ModifyPartition>\n\
             \x20           <ModifyPartition wcm:action=\"add\"><Order>2</Order><PartitionID>2</PartitionID></ModifyPartition>\n\
             \x20           <ModifyPartition wcm:action=\"add\"><Order>3</Order><PartitionID>3</PartitionID><Label>Windows</Label><Letter>C</Letter><Format>NTFS</Format></ModifyPartition>\n\
             \x20         </ModifyPartitions>\n\
             \x20       </Disk>\n\
             \x20     </DiskConfiguration>\n\
             \x20     <ImageInstall>\n\
             \x20       <OSImage>\n\
             \x20         <InstallFrom>\n\
             \x20           <MetaData wcm:action=\"add\"><Key>/IMAGE/NAME</Key><Value>{image}</Value></MetaData>\n\
             \x20         </InstallFrom>\n\
             \x20         <InstallTo><DiskID>0</DiskID><PartitionID>3</PartitionID></InstallTo>\n\
             \x20       </OSImage>\n\
             \x20     </ImageInstall>\n\
             \x20     <UserData>\n\
             \x20       <ProductKey><Key>{key}</Key><WillShowUI>OnError</WillShowUI></ProductKey>\n\
             \x20       <AcceptEula>true</AcceptEula>\n\
             \x20     </UserData>\n\
             {run_sync}"
        ),
    ));
    xml.push_str("  </settings>\n");

    // ---- specialize: computer name and time zone ----
    xml.push_str("  <settings pass=\"specialize\">\n");
    xml.push_str(&component(
        "Microsoft-Windows-Shell-Setup",
        &format!(
            "      <ComputerName>{computer}</ComputerName>\n\
             \x20     <TimeZone>{time_zone}</TimeZone>\n"
        ),
    ));
    xml.push_str("  </settings>\n");

    // ---- oobeSystem: regional settings, skip OOBE, local account, guest tools ----
    xml.push_str("  <settings pass=\"oobeSystem\">\n");
    xml.push_str(&component(
        "Microsoft-Windows-International-Core",
        &format!(
            "      <InputLocale>{loc}</InputLocale>\n\
             \x20     <SystemLocale>{loc}</SystemLocale>\n\
             \x20     <UILanguage>{ui}</UILanguage>\n\
             \x20     <UserLocale>{loc}</UserLocale>\n"
        ),
    ));
    xml.push_str(&component(
        "Microsoft-Windows-Shell-Setup",
        &format!(
            "      <OOBE>\n\
             \x20       <HideEULAPage>true</HideEULAPage>\n\
             \x20       <HideLocalAccountScreen>true</HideLocalAccountScreen>\n\
             \x20       <HideOEMRegistrationScreen>true</HideOEMRegistrationScreen>\n\
             \x20       <HideOnlineAccountScreens>true</HideOnlineAccountScreens>\n\
             \x20       <HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE>\n\
             \x20       <ProtectYourPC>3</ProtectYourPC>\n\
             \x20     </OOBE>\n\
             \x20     <UserAccounts>\n\
             \x20       <LocalAccounts>\n\
             \x20         <LocalAccount wcm:action=\"add\">\n\
             \x20           <Name>{user}</Name>\n\
             \x20           <DisplayName>{user}</DisplayName>\n\
             \x20           <Group>Administrators</Group>\n\
             \x20           <Password>\n\
             \x20             <Value>{password}</Value>\n\
             \x20             <PlainText>true</PlainText>\n\
             \x20           </Password>\n\
             \x20         </LocalAccount>\n\
             \x20       </LocalAccounts>\n\
             \x20     </UserAccounts>\n\
             \x20     <FirstLogonCommands>\n\
             \x20       <SynchronousCommand wcm:action=\"add\">\n\
             \x20         <Order>1</Order>\n\
             \x20         <CommandLine>net accounts /maxpwage:UNLIMITED</CommandLine>\n\
             \x20       </SynchronousCommand>\n\
             \x20       <SynchronousCommand wcm:action=\"add\">\n\
             \x20         <Order>2</Order>\n\
             \x20         <CommandLine>{tools}</CommandLine>\n\
             \x20       </SynchronousCommand>\n\
             \x20     </FirstLogonCommands>\n",
            tools = xml_escape(GUEST_TOOLS_COMMAND),
        ),
    ));
    xml.push_str("  </settings>\n</unattend>\n");
    xml
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(virtio_drivers: bool) -> UnattendConfig {
        UnattendConfig {
            edition: WindowsEdition::Pro,
            account: WindowsAccount {
                username: "alex".into(),
                password: "secret".into(),
            },
            computer_name: "WIN11".into(),
            ui_language: "en-US".into(),
            locale: "de-DE".into(),
            time_zone: "W. Europe Standard Time".into(),
            virtio_drivers,
        }
    }

    /// Text of every element with the given local name, in document order.
    fn texts(xml: &str, name: &str) -> Vec<String> {
        let doc = roxmltree::Document::parse(xml).expect("valid XML");
        doc.descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == name)
            .map(|n| n.text().unwrap_or("").to_string())
            .collect()
    }

    #[test]
    fn edition_keys_round_trip() {
        for e in WindowsEdition::ALL {
            assert_eq!(WindowsEdition::from_key(e.key()), Some(e));
        }
        assert_eq!(WindowsEdition::from_key("ultimate"), None);
        assert_eq!(WindowsEdition::Pro.key(), "pro");
        assert_eq!(WindowsEdition::Pro.label(), "Pro");
        assert_eq!(WindowsEdition::Home.image_name(), "Windows 11 Home");
        assert_eq!(
            WindowsEdition::Education.generic_install_key(),
            "YNMGQ-8RYV3-4PGQ3-C8XTP-7CFBY"
        );
    }

    #[test]
    fn validate_account_rules() {
        assert!(validate_account("alex", "pw", "pw").is_ok());
        assert_eq!(
            validate_account(" alex ", "pw", "pw").unwrap().username,
            "alex"
        );
        for bad in [
            "",
            "abcdefghijklmnopqrstu", // 21 chars
            "a/b",
            "a@b",
            "...",
            "Administrator",
            "administrator",
        ] {
            assert!(
                validate_account(bad, "pw", "pw").is_err(),
                "username {bad:?} must be rejected"
            );
        }
        assert!(validate_account("alex", "", "").is_err());
        assert_eq!(
            validate_account("alex", "pw", "px").unwrap_err(),
            "Passwords do not match."
        );
        let long = "p".repeat(128);
        assert!(validate_account("alex", &long, &long).is_err());
    }

    #[test]
    fn account_debug_redacts_password() {
        let acc = validate_account("alex", "hunter2", "hunter2").unwrap();
        let dbg = format!("{acc:?}");
        assert!(!dbg.contains("hunter2"));
        assert!(dbg.contains("<redacted>"));
        assert!(dbg.contains("alex"));
    }

    #[test]
    fn computer_name_edge_cases() {
        assert_eq!(
            derive_computer_name("win11.pro_test", "alex"),
            "WIN11-PRO-TEST"
        );
        assert_eq!(
            derive_computer_name("abcdefghijklmnopqrstuvwxy", "alex").len(),
            15
        );
        assert_eq!(derive_computer_name("12345", "alex"), "VKING-12345");
        assert_eq!(derive_computer_name("___", "alex"), "VKING-PC");
        assert_eq!(derive_computer_name("alex", "Alex"), "ALEX-PC");
    }

    #[test]
    fn locale_from_env_variants() {
        assert_eq!(
            locale_from_env_value("de_DE.UTF-8").as_deref(),
            Some("de-DE")
        );
        assert_eq!(locale_from_env_value("en_GB").as_deref(), Some("en-GB"));
        assert_eq!(
            locale_from_env_value("de_DE@euro").as_deref(),
            Some("de-DE")
        );
        for none in ["C.UTF-8", "POSIX", "C", ""] {
            assert_eq!(locale_from_env_value(none), None, "{none:?}");
        }
    }

    #[test]
    fn volume_label_language() {
        assert_eq!(
            language_from_volume_id("CCCOMA_X64FRE_DE-DE_DV9").as_deref(),
            Some("de-DE")
        );
        assert_eq!(
            language_from_volume_id("26100.1.240331-1435.GE_RELEASE_CLIENTPRO_OEMRET_X64FRE_EN-GB")
                .as_deref(),
            Some("en-GB")
        );
        assert_eq!(language_from_volume_id("ESD-ISO"), None);
    }

    #[test]
    fn time_zone_lookup() {
        assert_eq!(
            windows_time_zone_for_iana("Europe/Berlin"),
            Some("W. Europe Standard Time")
        );
        assert_eq!(
            windows_time_zone_for_iana("America/New_York"),
            Some("Eastern Standard Time")
        );
        assert_eq!(windows_time_zone_for_iana("Mars/Olympus"), None);
    }

    #[test]
    fn answer_file_is_valid_xml_with_expected_values() {
        let xml = build_autounattend_xml(&cfg(true));
        let doc = roxmltree::Document::parse(&xml).expect("valid XML");
        let passes: Vec<&str> = doc
            .descendants()
            .filter(|n| n.has_tag_name("settings"))
            .filter_map(|n| n.attribute("pass"))
            .collect();
        assert_eq!(passes, ["windowsPE", "specialize", "oobeSystem"]);

        assert_eq!(texts(&xml, "Value")[0], "Windows 11 Pro");
        assert!(texts(&xml, "Key").contains(&"VK7JG-NPHTM-C97JM-9MPGT-3V66T".to_string()));
        assert_eq!(texts(&xml, "HideOnlineAccountScreens"), ["true"]);
        assert_eq!(texts(&xml, "Group"), ["Administrators"]);
        assert_eq!(texts(&xml, "ComputerName"), ["WIN11"]);
        assert_eq!(texts(&xml, "TimeZone"), ["W. Europe Standard Time"]);
        assert_eq!(texts(&xml, "SystemLocale"), ["de-DE", "de-DE"]);
        assert_eq!(
            doc.descendants()
                .filter(|n| n.has_tag_name("PathAndCredentials"))
                .count(),
            15
        );
        assert_eq!(
            texts(&xml, "Path")
                .iter()
                .filter(|p| p.contains("LabConfig"))
                .count(),
            5
        );
        assert!(
            texts(&xml, "CommandLine")
                .iter()
                .any(|c| c.contains("virtio-win-guest-tools.exe"))
        );

        let no_virtio = build_autounattend_xml(&cfg(false));
        assert_eq!(
            roxmltree::Document::parse(&no_virtio)
                .unwrap()
                .descendants()
                .filter(|n| n.has_tag_name("PathAndCredentials"))
                .count(),
            0
        );
    }

    /// Manual inspection helper: `VKING_XML_OUT=/path/a.xml cargo test -p vmui-core
    /// dump_sample_answer_file -- --ignored`.
    #[test]
    #[ignore]
    fn dump_sample_answer_file() {
        let out = std::env::var("VKING_XML_OUT").expect("set VKING_XML_OUT");
        std::fs::write(out, build_autounattend_xml(&cfg(true))).unwrap();
    }

    #[test]
    fn account_values_are_escaped_and_preserved() {
        let mut c = cfg(true);
        c.account = WindowsAccount {
            username: "Jürgen".into(),
            password: "a&b<c>\"d'e€".into(),
        };
        let xml = build_autounattend_xml(&c);
        assert_eq!(texts(&xml, "Name"), ["Jürgen"]);
        assert_eq!(texts(&xml, "DisplayName"), ["Jürgen"]);
        let values = texts(&xml, "Value");
        assert!(values.contains(&"a&b<c>\"d'e€".to_string()));
    }
}
