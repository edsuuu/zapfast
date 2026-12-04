//! Messages this fork kept although WhatsApp would hide them: ones their
//! sender deleted for everyone, and view-once media. The message row keeps
//! its content; this table only says why it is still there, for the label on
//! its bubble. A row goes with its message.

use rusqlite::params;

use super::{Archive, Result};
use crate::model::Kept;

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS kept_messages (
    chat TEXT NOT NULL,
    id TEXT NOT NULL,
    kind TEXT NOT NULL,
    PRIMARY KEY (chat, id)
);
CREATE TRIGGER IF NOT EXISTS delete_kept_messages AFTER DELETE ON messages BEGIN
    DELETE FROM kept_messages WHERE chat = OLD.chat AND id = OLD.id;
END;
";

impl Archive {
    /// Records why a message was kept. A message kept as view-once that its
    /// sender then deleted is marked deleted.
    pub fn mark_kept(&self, chat: &str, id: &str, kept: Kept) -> Result<()> {
        self.connection.execute(
            "INSERT INTO kept_messages (chat, id, kind) VALUES (?1, ?2, ?3)
             ON CONFLICT (chat, id) DO UPDATE SET kind = excluded.kind",
            params![chat, id, kept.as_str()],
        )?;
        Ok(())
    }

    /// Why one message was kept, if it was.
    pub fn kept(&self, chat: &str, id: &str) -> Result<Option<Kept>> {
        let mut statement = self
            .connection
            .prepare_cached("SELECT kind FROM kept_messages WHERE chat = ?1 AND id = ?2")?;
        let mut rows = statement.query(params![chat, id])?;
        Ok(match rows.next()? {
            Some(row) => Kept::parse(&row.get::<_, String>(0)?),
            None => None,
        })
    }

    /// The kept messages of one chat.
    pub fn kept_in(&self, chat: &str) -> Result<Vec<(String, Kept)>> {
        let mut statement = self
            .connection
            .prepare("SELECT id, kind FROM kept_messages WHERE chat = ?1")?;
        let rows = statement.query_map(params![chat], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut marks = Vec::new();
        for row in rows {
            let (id, kind) = row?;
            if let Some(kept) = Kept::parse(&kind) {
                marks.push((id, kept));
            }
        }
        Ok(marks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kept_mark_goes_with_its_message() {
        let archive = Archive::in_memory().unwrap();
        let message = super::super::tests::message("chat@s.whatsapp.net", "m1", 10, false);
        archive.insert_message(&message, None).unwrap();
        archive
            .mark_kept("chat@s.whatsapp.net", "m1", Kept::ViewOnce)
            .unwrap();
        assert_eq!(
            archive.kept("chat@s.whatsapp.net", "m1").unwrap(),
            Some(Kept::ViewOnce)
        );
        archive
            .mark_kept("chat@s.whatsapp.net", "m1", Kept::Deleted)
            .unwrap();
        assert_eq!(
            archive.kept_in("chat@s.whatsapp.net").unwrap(),
            [("m1".to_owned(), Kept::Deleted)]
        );
        archive
            .delete_message_aliases(&["chat@s.whatsapp.net".to_owned()], "m1")
            .unwrap();
        assert!(archive.kept_in("chat@s.whatsapp.net").unwrap().is_empty());
    }
}
