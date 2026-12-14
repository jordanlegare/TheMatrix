//! Read-only desktop selection state lives and expires with each timeline row.
use crate::matrix::{RoomTimelineContent, RoomTimelineEntry};
use iced::{
    Element, Length,
    widget::{column, container, keyed_column, text, text_editor},
};
use text_editor::{Action, Binding, Content};
use uuid::Uuid;

use super::Message;

pub(super) struct Entry {
    key: Uuid,
    event_id: String,
    sender: String,
    body: Content,
    file_bytes: Option<u64>,
}

impl From<RoomTimelineEntry> for Entry {
    fn from(entry: RoomTimelineEntry) -> Self {
        let (body, file_bytes) = match entry.content {
            RoomTimelineContent::Chat { body } => (body, None),
            RoomTimelineContent::FileShared {
                filename,
                total_bytes,
            } => (filename, Some(total_bytes)),
        };
        Self {
            key: Uuid::new_v4(),
            event_id: entry.event_id,
            sender: entry.sender,
            body: Content::with_text(&body),
            file_bytes,
        }
    }
}

pub(super) fn append(rows: &mut Vec<Entry>, entry: Entry) -> bool {
    const LIMIT: usize = 500;
    if rows.iter().any(|row| row.event_id == entry.event_id) {
        return false;
    }
    rows.push(entry);
    if rows.len() > LIMIT {
        rows.drain(..rows.len() - LIMIT);
    }
    true
}

pub(super) fn select(rows: &mut [Entry], key: Uuid, action: Action) {
    // IME events can bypass key bindings. Never apply an edit to room history.
    if !action.is_edit()
        && let Some(row) = rows.iter_mut().find(|row| row.key == key)
    {
        row.body.perform(action);
    }
}

fn read_only(binding: &Binding<Message>) -> bool {
    matches!(
        binding,
        Binding::Copy
            | Binding::Move(_)
            | Binding::Select(_)
            | Binding::SelectWord
            | Binding::SelectLine
            | Binding::SelectAll
            | Binding::Unfocus
    )
}

pub(super) fn view(rows: &[Entry]) -> Element<'_, Message> {
    let header = text("Conversation").size(18);
    if rows.is_empty() {
        return column![
            header,
            text("Send the first message or share a file with this room.").size(14)
        ]
        .spacing(8)
        .into();
    }

    // Key the editors so a trimmed row cannot shift focus to an unrelated event.
    let messages = keyed_column(rows.iter().map(|row| {
        let key = row.key;
        let sender = match row.file_bytes {
            Some(_) => text(format!("{} shared a file", row.sender)),
            None => text(&row.sender),
        };
        let body = text_editor(&row.body)
            .size(14)
            .padding(0)
            .height(Length::Shrink)
            .wrapping(text::Wrapping::WordOrGlyph)
            .style(|theme, status| text_editor::Style {
                background: iced::Color::TRANSPARENT.into(),
                border: iced::Border::default(),
                ..text_editor::default(theme, status)
            })
            .key_binding(|press| Binding::from_key_press(press).filter(read_only))
            .on_action(move |action| Message::HistorySelection(key, action));
        let mut contents = column![sender.size(12), body].spacing(4);
        if let Some(bytes) = row.file_bytes {
            contents =
                contents.push(text(format!("{bytes} bytes · encrypted file share")).size(11));
        }
        let card = container(contents)
            .padding(10)
            .width(Length::Fill)
            .style(container::rounded_box);
        (key, card.into())
    }))
    .spacing(8);
    column![
        header,
        text(if cfg!(target_os = "macos") {
            "Drag to select · ⌘C to copy · ⌘V to paste in the message box"
        } else {
            "Drag to select · Ctrl+C to copy · Ctrl+V to paste in the message box"
        })
        .size(12),
        messages
    ]
    .spacing(8)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use text_editor::{Edit, Motion};

    fn chat(id: &str, body: &str) -> Entry {
        RoomTimelineEntry {
            event_id: id.into(),
            sender: "@peer:example.org".into(),
            content: RoomTimelineContent::Chat { body: body.into() },
        }
        .into()
    }

    #[test]
    fn selection_is_local_read_only_and_survives_new_messages() {
        let mut rows = vec![chat("one", "café\n🌍 hello")];
        let key = rows[0].key;
        select(&mut rows, key, Action::Select(Motion::Right));
        assert_eq!(rows[0].body.selection().as_deref(), Some("c"));
        select(&mut rows, key, Action::SelectAll);
        append(&mut rows, chat("two", "new message"));
        for edit in [
            Edit::Insert('x'),
            Edit::Delete,
            Edit::Paste("replacement".to_owned().into()),
        ] {
            select(&mut rows, key, Action::Edit(edit));
        }
        assert_eq!(rows[0].body.selection().as_deref(), Some("café\n🌍 hello"));
        assert_eq!(rows[1].body.selection(), None);
        assert!(read_only(&Binding::Copy));
        assert!(!read_only(&Binding::Cut));
        assert!(!read_only(&Binding::Paste));
    }

    #[test]
    fn filename_selection_excludes_sender_and_size() {
        let mut rows = vec![Entry::from(RoomTimelineEntry {
            event_id: "file".into(),
            sender: "@sender:example.org".into(),
            content: RoomTimelineContent::FileShared {
                filename: "résumé 2026.pdf".into(),
                total_bytes: 123,
            },
        })];
        let key = rows[0].key;
        select(&mut rows, key, Action::SelectAll);
        assert_eq!(rows[0].body.selection().as_deref(), Some("résumé 2026.pdf"));
    }

    #[test]
    fn stale_input_cannot_select_a_replacement_row() {
        let mut rows = vec![chat("same", "before")];
        let key = rows[0].key;
        rows.clear();
        append(&mut rows, chat("same", "after"));
        select(&mut rows, key, Action::SelectAll);
        assert_eq!(rows[0].body.selection(), None);
    }
}
