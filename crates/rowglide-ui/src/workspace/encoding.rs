//! Toolbar menu showing and changing the character encoding of CSV/TSV sources.

use super::{Workspace, state::TabState};
use crate::i18n::{tr, tr_string};
use gpui_kit::component::{
    Disableable, IconName, Sizable,
    button::{Button, ButtonVariants},
    menu::{DropdownMenu, PopupMenuItem},
};
use gpui_kit::*;
use rowglide_core::{EncodingOrigin, SourceEncoding, TextEncoding};

impl Workspace {
    /// Encoding button for the active CSV/TSV `tab`, or `None` for sources without an
    /// encoding (Parquet and fixtures).
    ///
    /// The label names the encoding the file is read in; a warning icon marks a lossy
    /// conversion. Its menu offers automatic detection followed by
    /// `TextEncoding::choices`, checking the current origin and encoding; picking one
    /// rereads the file through `Workspace::change_encoding`. Disabled while the source
    /// is changed or being reinspected.
    pub(super) fn render_encoding(
        &self,
        tab: &TabState,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let current = tab.source.encoding?;
        let blocked = tab.changed || self.reload.source.is_some();
        let weak = cx.entity().downgrade();
        let mut button = Button::new("encoding-menu")
            .small()
            .ghost()
            .label(current.encoding.name())
            .accessibility_label(tr!("encoding.label"))
            .tooltip(tooltip(current))
            .disabled(blocked);
        if current.lossy {
            button = button.icon(IconName::TriangleAlert);
        }
        let button = button.dropdown_menu(move |menu, _, _| {
            let pick = |encoding: Option<TextEncoding>| {
                let weak = weak.clone();
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    let _ = weak.update(cx, |this, cx| this.change_encoding(encoding, window, cx));
                }
            };
            let mut menu = menu
                .scrollable(true)
                .max_h(px(420.))
                .item(
                    PopupMenuItem::new(tr!("encoding.auto"))
                        .checked(current.origin == EncodingOrigin::Detected)
                        .on_click(pick(None)),
                )
                .separator();
            for &encoding in TextEncoding::choices() {
                menu = menu.item(
                    PopupMenuItem::new(choice_label(encoding))
                        .checked(encoding == current.encoding)
                        .on_click(pick(Some(encoding))),
                );
            }
            menu
        });
        Some(button.into_any_element())
    }
}

/// Tooltip describing how `encoding` was decided and whether bytes were replaced.
fn tooltip(encoding: SourceEncoding) -> SharedString {
    let origin = match encoding.origin {
        EncodingOrigin::Detected => tr_string!("encoding.detected"),
        EncodingOrigin::Chosen => tr_string!("encoding.chosen"),
    };
    let mut text = tr_string!(
        "encoding.tooltip",
        encoding = encoding.encoding,
        origin = origin
    );
    if encoding.lossy {
        text.push('\n');
        text.push_str(&tr_string!("encoding.lossy_hint"));
    }
    text.into()
}

/// Menu label for `encoding`: its canonical name, followed by the script or region
/// it is used for when known (for example `GBK · Simplified Chinese`).
fn choice_label(encoding: TextEncoding) -> SharedString {
    match script_key(encoding) {
        Some(key) => format!("{} · {}", encoding.name(), tr_string!(key)).into(),
        None => encoding.name().into(),
    }
}

/// Translation key naming the script or region an encoding is used for, or `None`
/// for encodings without a description.
fn script_key(encoding: TextEncoding) -> Option<&'static str> {
    Some(match encoding.name() {
        "UTF-8" | "UTF-16LE" | "UTF-16BE" => "encoding.script.unicode",
        "GBK" => "encoding.script.simplified_chinese",
        "gb18030" => "encoding.script.simplified_chinese_full",
        "Big5" => "encoding.script.traditional_chinese",
        "Shift_JIS" | "EUC-JP" | "ISO-2022-JP" => "encoding.script.japanese",
        "EUC-KR" => "encoding.script.korean",
        "windows-1252" | "ISO-8859-15" => "encoding.script.western",
        "windows-1250" | "ISO-8859-2" => "encoding.script.central_european",
        "windows-1251" => "encoding.script.cyrillic",
        "KOI8-R" => "encoding.script.russian",
        "KOI8-U" => "encoding.script.ukrainian",
        "windows-1253" => "encoding.script.greek",
        "windows-1254" => "encoding.script.turkish",
        "windows-1255" => "encoding.script.hebrew",
        "windows-1256" => "encoding.script.arabic",
        "windows-1257" => "encoding.script.baltic",
        "windows-1258" => "encoding.script.vietnamese",
        "windows-874" => "encoding.script.thai",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use rowglide_core::TextEncoding;

    /// Every offered encoding has a translated description in both languages.
    #[test]
    fn every_choice_has_a_description() {
        for locale in ["en", "zh-CN"] {
            for &encoding in TextEncoding::choices() {
                let key = super::script_key(encoding);
                assert!(key.is_some(), "{encoding}");
                let label = rust_i18n::t!(key.unwrap_or_default(), locale = locale);
                assert!(!label.starts_with("encoding."), "{locale}: {encoding}");
            }
        }
    }
}
