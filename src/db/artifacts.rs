use super::Db;
use crate::api::{types::MessageContent, ContentBlock, Message};
use crate::session::ArchivedMessage;
use anyhow::{ensure, Result};
use rusqlite::OptionalExtension;
use std::fmt::Write;

impl Db {
    pub(crate) fn store_artifact(
        &self,
        session: &str,
        id: &str,
        call: &str,
        tool: &str,
        failed: bool,
        body: &str,
    ) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute("INSERT INTO tool_artifacts(session_id,id,call_id,tool,failed,body) VALUES (?1,?2,?3,?4,?5,?6)",
            (session,id,call,tool,failed,body))?;
        // Keep the newest 64 results, up to 16 MiB of captured text per session.
        tx.execute(
            "DELETE FROM tool_artifacts WHERE rowid IN (
            SELECT seq FROM (
                SELECT rowid AS seq, row_number() OVER (ORDER BY rowid DESC) AS pos,
                sum(length(CAST(body AS BLOB))) OVER (ORDER BY rowid DESC) AS bytes
                FROM tool_artifacts WHERE session_id=?1
            ) WHERE pos>64 OR bytes>16777216)",
            [session],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn artifact(&self, session: &str, id: &str) -> Result<String> {
        self.conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT body FROM tool_artifacts WHERE session_id=?1 AND id=?2",
                (session, id),
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Artifact unavailable in this session. List current results with /artifacts."
                )
            })
    }

    pub(crate) fn artifact_list(&self, session: &str) -> Result<String> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id,tool,failed,length(CAST(body AS BLOB)) FROM tool_artifacts WHERE session_id=?1 ORDER BY rowid DESC")?;
        let mut rows = stmt.query([session])?;
        let mut text = String::from("ID            Status    Bytes     Tool");
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let tool: String = row.get(1)?;
            let status = if row.get::<_, bool>(2)? {
                "error"
            } else {
                "ok"
            };
            let _ = write!(
                text,
                "\n{id:<12}  {status:<8}  {:<8}  {}",
                row.get::<_, usize>(3)?,
                crate::utils::truncate_str(&tool, 14)
            );
        }
        if !text.contains('\n') {
            return Ok("No saved tool outputs in this session.".into());
        }
        Ok(text)
    }

    /// Start a new archive from the selected active history. Nothing after the
    /// cut, including result bodies, should be reachable from the new session.
    pub(crate) fn fork_session(&self, parent: &str, messages: &[Message]) -> Result<String> {
        let id = crate::session::new_session_id();
        let archive: Vec<_> = messages.iter().cloned().map(ArchivedMessage::new).collect();
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let inserted = tx.execute("INSERT INTO sessions (id,model,model_profile,model_binding,name,project,cwd)
            SELECT ?1,model,model_profile,model_binding,'Fork of ' || id,project,cwd FROM sessions WHERE id=?2", (&id,parent))?;
        ensure!(inserted == 1, "Source session no longer exists");
        Self::write_conversation(&tx, &id, messages, None, &archive)?;
        let mut refs = std::collections::HashSet::new();
        for message in messages {
            if let MessageContent::Blocks(blocks) = &message.content {
                for block in blocks {
                    if let ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        ..
                    } = block
                    {
                        if let Some((key, _)) = content
                            .strip_prefix("[Artifact ")
                            .and_then(|s| s.split_once(']'))
                        {
                            refs.insert((key, tool_use_id.as_str()));
                        }
                    }
                }
            }
        }
        {
            let mut stmt = tx.prepare(
                "SELECT id,call_id FROM tool_artifacts WHERE session_id=?1 ORDER BY rowid",
            )?;
            let mut rows = stmt.query([parent])?;
            while let Some(row) = rows.next()? {
                let key: String = row.get(0)?;
                let call: String = row.get(1)?;
                if refs.contains(&(key.as_str(), call.as_str())) {
                    tx.execute("INSERT INTO tool_artifacts(session_id,id,call_id,tool,failed,body)
                        SELECT ?1,id,call_id,tool,failed,body FROM tool_artifacts WHERE session_id=?2 AND id=?3",(&id,parent,key))?;
                }
            }
        }
        tx.commit()?;
        Ok(id)
    }
}
