use gw_gamedef::formats::{self, Mode};
use gw_gamedef::{ContentType, ItemId, RenderedItem};

/// The first byte picks the format and whether the item is set or taken out. The rest is split on
/// NUL into the existing file, then the locator, key and value of one item.
pub fn check(data: &[u8]) {
    let Some((&selector, rest)) = data.split_first() else {
        return;
    };
    let content = match selector % 4 {
        0 => ContentType::Ini,
        1 => ContentType::Json,
        2 => ContentType::Xml,
        _ => ContentType::Raw,
    };
    let Ok(text) = std::str::from_utf8(rest) else {
        return;
    };
    let mut parts = text.splitn(5, '\0');
    let existing = parts.next().unwrap_or_default();
    let item = RenderedItem {
        id: ItemId {
            path: parts.next().unwrap_or_default().to_owned(),
            category: parts.next().unwrap_or_default().to_owned(),
            key: parts.next().unwrap_or_default().to_owned(),
        },
        value: parts.next().unwrap_or_default().to_owned(),
        duplicate_key: selector & 0x80 != 0,
        remove: selector & 0x40 != 0,
    };
    // A `-` step appends to an array on every apply by design (docs/dev/game-definitions.md), so
    // only the first apply is checked, for panics.
    let appends = content == ContentType::Json
        && (item.id.key == "-" || item.id.path.split('/').any(|step| step == "-"));
    let items = [item];
    if let Ok(first) = formats::apply(content, Some(existing), &items, Mode::Merge)
        && !appends
    {
        let second = formats::apply(content, Some(&first), &items, Mode::Merge);
        assert_eq!(
            second.as_deref(),
            Ok(first.as_str()),
            "{content:?} is not idempotent"
        );
    }
}
