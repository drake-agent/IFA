//! The phone's clipboard for typing (device-protocol.md §11): a new
//! connection per call, and app-provided content is never read.

use std::time::Duration;

use idevice::ReadWrite;
use idevice::core_device::{
    DataInclusionPolicy, GENERAL_PASTEBOARD, PasteboardPayload, PasteboardServiceClient, PasteboardSnapshot,
};

use super::tunnel::{ServiceError, Tunnel, client};
use super::util::within;
use crate::model::link::Clip;

pub const PASTEBOARD: &str = "com.apple.coredevice.pasteboardservice";
const LIMIT: Duration = Duration::from_secs(8);
const RESOLVE_LIMIT: Duration = Duration::from_secs(2);

const TEXT_KINDS: &[&str] = &["public.utf8-plain-text", "public.plain-text", "public.text"];
const IMAGE_KINDS: &[&str] = &["public.png", "public.jpeg", "public.tiff"];

type Board = PasteboardServiceClient<Box<dyn ReadWrite>>;

async fn connect(tunnel: &Tunnel) -> Result<Board, String> {
    within(LIMIT, async {
        client::<Board>(tunnel, PASTEBOARD).await.map_err(|e| match e {
            ServiceError::Missing(n) => format!("{n} is not on offer"),
            ServiceError::Connect(e) => e,
        })
    })
    .await
}

/// What a snapshot holds, before anything promised is fetched.
#[derive(Debug, Clone, PartialEq)]
pub enum Seen {
    Empty,
    /// Something copied in an app: never read.
    AppContent,
    Text(Option<Vec<u8>>),
    /// Kind, and the bytes when inlined.
    Image(String, Option<Vec<u8>>),
    Unknown,
}

/// Judge a snapshot: any kind the service does not hold itself means app content.
pub fn judge(snapshot: &PasteboardSnapshot) -> (Seen, Option<(i64, String)>) {
    let entries: Vec<(usize, &str, &PasteboardPayload)> = snapshot
        .items
        .iter()
        .flat_map(|item| item.data.iter().map(move |e| (item.index, e.uti.as_str(), &e.payload)))
        .collect();
    let declared = snapshot.items.iter().flat_map(|i| i.types.iter().map(String::as_str));
    let own = |k: &str| TEXT_KINDS.contains(&k) || IMAGE_KINDS.contains(&k);
    if declared.chain(entries.iter().map(|e| e.1)).any(|k| !own(k)) {
        return (Seen::AppContent, None);
    }
    if entries.is_empty() {
        return (Seen::Empty, None);
    }
    for kinds in [TEXT_KINDS, IMAGE_KINDS] {
        for kind in kinds {
            if let Some((index, uti, payload)) = entries.iter().find(|e| e.1 == *kind) {
                let bytes = match payload {
                    PasteboardPayload::Inline(b) => Some(b.clone()),
                    PasteboardPayload::Promised { .. } => None,
                    PasteboardPayload::Error(_) => return (Seen::Unknown, None),
                };
                let promise = if bytes.is_none() { Some((*index as i64, uti.to_string())) } else { None };
                let seen = if kinds == TEXT_KINDS { Seen::Text(bytes) } else { Seen::Image(uti.to_string(), bytes) };
                return (seen, promise);
            }
        }
    }
    (Seen::Unknown, None)
}

fn into_clip(seen: Seen, bytes: Option<Vec<u8>>) -> Clip {
    match seen {
        Seen::Empty => Clip::Empty,
        Seen::AppContent => Clip::AppContent,
        Seen::Unknown => Clip::Unknown,
        Seen::Text(inline) => match inline.or(bytes) {
            Some(b) => match String::from_utf8(b) {
                Ok(s) if s.is_empty() => Clip::Empty,
                Ok(s) => Clip::Text(s),
                Err(_) => Clip::Unknown,
            },
            None => Clip::Unknown,
        },
        Seen::Image(kind, inline) => match inline.or(bytes) {
            Some(b) => Clip::Image { kind, bytes: b },
            None => Clip::Unknown,
        },
    }
}

async fn peek_on(board: &mut Board) -> Clip {
    let Ok(snapshot) = within(LIMIT, board.get_with_policy(GENERAL_PASTEBOARD, DataInclusionPolicy::AllPromised)).await
    else {
        return Clip::Unknown;
    };
    let (seen, promise) = judge(&snapshot);
    let bytes = match promise {
        Some((index, uti)) => match within(RESOLVE_LIMIT, board.resolve(GENERAL_PASTEBOARD, index, &uti)).await {
            Ok(Some(b)) => Some(b),
            _ => return Clip::Unknown,
        },
        None => None,
    };
    into_clip(seen, bytes)
}

async fn write_on(board: &mut Board, clip: &Clip) -> crate::reply::Res<()> {
    let result = match clip {
        Clip::Image { kind, bytes } => {
            tokio::time::timeout(LIMIT, board.set_image(bytes, kind, GENERAL_PASTEBOARD)).await
        }
        Clip::Text(s) => tokio::time::timeout(LIMIT, board.set_text(s, GENERAL_PASTEBOARD)).await,
        _ => tokio::time::timeout(LIMIT, board.set_text("", GENERAL_PASTEBOARD)).await,
    };
    // Once the write RPC is dispatched, an error or timeout may still have mutated the clipboard.
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(crate::reply::Fail::unknown(crate::codes::CLIPBOARD_FAILED, format!("set clipboard: {e}"))),
        Err(_) => Err(crate::reply::Fail::unknown(crate::codes::CLIPBOARD_FAILED, "set clipboard: no answer")),
    }
}

/// What the clipboard holds, as far as it may be known.
pub async fn peek(tunnel: &Tunnel) -> Clip {
    let Ok(mut board) = connect(tunnel).await else { return Clip::Unknown };
    peek_on(&mut board).await
}

/// Put text or an image on the clipboard, checking `before_write` after connecting
/// and right before the write leaves.
pub async fn set(
    tunnel: &Tunnel,
    clip: &Clip,
    before_write: &(dyn Fn() -> crate::reply::Res<()> + Sync),
) -> crate::reply::Res<()> {
    let mut board = connect(tunnel)
        .await
        .map_err(|e| crate::reply::Fail::not_sent(crate::codes::CLIPBOARD_FAILED, format!("set clipboard: {e}")))?;
    before_write()?;
    write_on(&mut board, clip).await
}

/// Restore `saved` on a single pasteboard connection only while unpaused and the
/// clipboard still holds `expected_typed`.
pub async fn restore_if_unchanged(
    tunnel: &Tunnel,
    expected_typed: &str,
    saved: &Clip,
    before_write: &(dyn Fn() -> crate::reply::Res<()> + Sync),
) -> crate::reply::Res<bool> {
    before_write()?;
    let mut board = connect(tunnel)
        .await
        .map_err(|e| crate::reply::Fail::not_sent(crate::codes::CLIPBOARD_FAILED, format!("set clipboard: {e}")))?;
    before_write()?;
    if peek_on(&mut board).await != Clip::Text(expected_typed.to_string()) {
        return Ok(false);
    }
    before_write()?;
    write_on(&mut board, saved).await.map(|()| true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use idevice::core_device::{PasteboardEntry, PasteboardItem};

    type Items<'a> = Vec<(Vec<&'a str>, Vec<(&'a str, PasteboardPayload)>)>;

    fn snap(items: Items<'_>) -> PasteboardSnapshot {
        PasteboardSnapshot {
            pasteboard_name: None,
            change_count: None,
            items: items
                .into_iter()
                .enumerate()
                .map(|(index, (types, data))| PasteboardItem {
                    index,
                    types: types.into_iter().map(String::from).collect(),
                    data: data.into_iter().map(|(u, p)| PasteboardEntry { uti: u.into(), payload: p }).collect(),
                })
                .collect(),
        }
    }

    #[test]
    fn app_content_is_never_read() {
        let promised = || PasteboardPayload::Promised { size: None };
        assert_eq!(judge(&snap(vec![])).0, Seen::Empty);
        let s = snap(vec![(
            vec!["com.apple.notes.richtext", "public.utf8-plain-text"],
            vec![("public.utf8-plain-text", promised())],
        )]);
        assert_eq!(judge(&s), (Seen::AppContent, None));
        let s = snap(vec![(vec!["public.utf8-plain-text"], vec![("public.utf8-plain-text", promised())])]);
        assert_eq!(judge(&s), (Seen::Text(None), Some((0, "public.utf8-plain-text".into()))));
        let s = snap(vec![(vec!["public.png"], vec![("public.png", PasteboardPayload::Inline(vec![1, 2]))])]);
        assert_eq!(judge(&s), (Seen::Image("public.png".into(), Some(vec![1, 2])), None));
        assert_eq!(into_clip(Seen::Text(None), Some(b"hi".to_vec())), Clip::Text("hi".into()));
        assert_eq!(into_clip(Seen::Text(None), None), Clip::Unknown);
    }
}
