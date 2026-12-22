//! Windows file associations for the current user.
//!
//! The Windows release is a single executable without an installer, so nothing tells
//! Windows which files it opens, and Windows 11 may not keep an unregistered program
//! picked in "Open with". On every release start, RowGlide registers itself under
//! `HKEY_CURRENT_USER` (no administrator rights): one ProgID per format, the
//! extensions' "Open with" lists, the `Applications` entry for the executable and the
//! capabilities that list it in Settings > Default apps. Commands point at the running
//! executable, so moving it and starting it once updates them. An extension no program
//! claims (often `.parquet`) opens with RowGlide directly; for other extensions Windows
//! only lets the user choose RowGlide, since a program cannot set the user's choice.

/// Application name shown in "Open with" and Settings > Default apps.
const APPLICATION: &str = "RowGlide";

/// Registry path of RowGlide's capabilities, below `HKEY_CURRENT_USER`.
const CAPABILITIES: &str = r"Software\RowGlide\Capabilities";

/// Settings page listing the extensions RowGlide registered, where the user can choose it;
/// Windows versions without per-app pages open the general Default apps page.
#[cfg(windows)]
pub(super) const SETTINGS_PAGE: &str = "ms-settings:defaultapps?registeredAppUser=RowGlide";

/// A format RowGlide opens: its ProgID, the description Explorer shows for such files
/// when RowGlide is their default, and its extensions with the leading dot.
struct Format {
    /// Programmatic identifier naming RowGlide's handling of the format.
    prog_id: &'static str,
    /// File type description, e.g. in Explorer's Type column.
    description: &'static str,
    /// Extensions, lowercase with the leading dot.
    extensions: &'static [&'static str],
}

/// Every format the backend opens by extension; compressed text files (`.csv.gz`) are
/// left out because their extension belongs to the compression format.
const FORMATS: [Format; 4] = [
    Format {
        prog_id: "RowGlide.Parquet",
        description: "Apache Parquet file",
        extensions: &[".parquet", ".pq"],
    },
    Format {
        prog_id: "RowGlide.Csv",
        description: "CSV file",
        extensions: &[".csv"],
    },
    Format {
        prog_id: "RowGlide.Tsv",
        description: "TSV file",
        extensions: &[".tsv"],
    },
    Format {
        prog_id: "RowGlide.JsonLines",
        description: "JSON Lines file",
        extensions: &[".jsonl", ".ndjson"],
    },
];

/// Data of one registry value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Data {
    /// A `REG_SZ` string.
    Text(String),
    /// An empty `REG_NONE` value, whose presence is the information (`OpenWithProgids`).
    Marker,
}

/// One registry value RowGlide writes below `HKEY_CURRENT_USER`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    /// Key path relative to `HKEY_CURRENT_USER`.
    pub(super) key: String,
    /// Value name; empty for the key's default value.
    pub(super) name: String,
    /// The value's data.
    pub(super) data: Data,
}

/// The registry values that associate RowGlide's formats with the executable at
/// `path`, whose file name is `file`.
///
/// Extensions' default ProgIDs are not included; `register` sets those only for
/// extensions nothing else claims.
pub(super) fn entries(path: &str, file: &str) -> Vec<Entry> {
    let command = format!("\"{path}\" \"%1\"");
    let icon = format!("\"{path}\",0");
    let mut entries = Vec::new();
    let mut add = |key: String, name: &str, data: Data| {
        entries.push(Entry {
            key,
            name: name.to_owned(),
            data,
        });
    };
    let text = |value: &str| Data::Text(value.to_owned());
    let application = format!(r"Software\Classes\Applications\{file}");
    for format in &FORMATS {
        let class = format!(r"Software\Classes\{}", format.prog_id);
        add(class.clone(), "", text(format.description));
        add(format!(r"{class}\DefaultIcon"), "", text(&icon));
        add(format!(r"{class}\shell\open\command"), "", text(&command));
        for extension in format.extensions {
            add(
                format!(r"Software\Classes\{extension}\OpenWithProgids"),
                format.prog_id,
                Data::Marker,
            );
            add(
                format!(r"{application}\SupportedTypes"),
                extension,
                text(""),
            );
            add(
                format!(r"{CAPABILITIES}\FileAssociations"),
                extension,
                text(format.prog_id),
            );
        }
    }
    add(application.clone(), "FriendlyAppName", text(APPLICATION));
    add(format!(r"{application}\DefaultIcon"), "", text(&icon));
    add(
        format!(r"{application}\shell\open\command"),
        "",
        text(&command),
    );
    add(
        CAPABILITIES.to_owned(),
        "ApplicationName",
        text(APPLICATION),
    );
    add(
        CAPABILITIES.to_owned(),
        "ApplicationDescription",
        text("Browse Parquet, CSV and JSON Lines files"),
    );
    add(CAPABILITIES.to_owned(), "ApplicationIcon", text(&icon));
    add(
        r"Software\RegisteredApplications".to_owned(),
        APPLICATION,
        text(CAPABILITIES),
    );
    entries
}

/// Register the running executable's file associations for the current user.
///
/// Release builds call this on every start, any build when the user asks to make
/// RowGlide the default app. Writes every value of `entries`, then makes RowGlide the
/// default program of each extension whose merged `HKEY_CLASSES_ROOT` key names no
/// ProgID. Blocks on registry calls; call it off the GUI thread. Failures are returned
/// for the caller to report, leaving earlier values written.
#[cfg(windows)]
pub(super) fn register() -> std::io::Result<()> {
    use std::io;
    use winreg::{
        RegKey, RegValue,
        enums::{HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, RegType},
    };

    let executable = std::env::current_exe()?;
    let (Some(path), Some(file)) = (
        executable.to_str(),
        executable.file_name().and_then(|file| file.to_str()),
    ) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the executable path is not valid Unicode",
        ));
    };
    let entries = entries(path, file);
    let user = RegKey::predef(HKEY_CURRENT_USER);
    for entry in &entries {
        let (key, _) = user.create_subkey(&entry.key)?;
        match &entry.data {
            Data::Text(text) => key.set_value(&entry.name, text)?,
            Data::Marker => key.set_raw_value(
                &entry.name,
                &RegValue {
                    bytes: Vec::new().into(),
                    vtype: RegType::REG_NONE,
                },
            )?,
        }
    }
    let classes = RegKey::predef(HKEY_CLASSES_ROOT);
    for format in &FORMATS {
        for extension in format.extensions {
            let claimed = classes
                .open_subkey(extension)
                .and_then(|key| key.get_value::<String, _>(""))
                .is_ok_and(|prog_id| !prog_id.is_empty());
            if !claimed {
                let (key, _) = user.create_subkey(format!(r"Software\Classes\{extension}"))?;
                key.set_value("", &format.prog_id)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Data, Entry, entries};

    /// Find the data of one value among `entries`.
    fn find<'a>(entries: &'a [Entry], key: &str, name: &str) -> Option<&'a Data> {
        entries
            .iter()
            .find(|entry| entry.key == key && entry.name == name)
            .map(|entry| &entry.data)
    }

    /// Commands quote the executable and the opened file, every extension lists its
    /// ProgID and the capabilities map it, and the application is registered.
    #[test]
    fn entries_point_at_the_executable() {
        let entries = entries(r"C:\Tools\Row Glide\rowglide.exe", "rowglide.exe");
        let command = Data::Text(r#""C:\Tools\Row Glide\rowglide.exe" "%1""#.into());
        assert_eq!(
            find(
                &entries,
                r"Software\Classes\RowGlide.Parquet\shell\open\command",
                ""
            ),
            Some(&command)
        );
        assert_eq!(
            find(
                &entries,
                r"Software\Classes\Applications\rowglide.exe\shell\open\command",
                ""
            ),
            Some(&command)
        );
        assert_eq!(
            find(
                &entries,
                r"Software\Classes\.pq\OpenWithProgids",
                "RowGlide.Parquet"
            ),
            Some(&Data::Marker)
        );
        assert_eq!(
            find(
                &entries,
                r"Software\RowGlide\Capabilities\FileAssociations",
                ".ndjson"
            ),
            Some(&Data::Text("RowGlide.JsonLines".into()))
        );
        assert_eq!(
            find(&entries, r"Software\RegisteredApplications", "RowGlide"),
            Some(&Data::Text(r"Software\RowGlide\Capabilities".into()))
        );
        for extension in [".parquet", ".pq", ".csv", ".tsv", ".jsonl", ".ndjson"] {
            assert!(
                find(
                    &entries,
                    r"Software\Classes\Applications\rowglide.exe\SupportedTypes",
                    extension
                )
                .is_some(),
                "{extension}"
            );
        }
    }
}
