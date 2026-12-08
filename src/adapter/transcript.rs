//! Where a harness keeps a session's transcript

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::id::SessionId;

/// <claude home>/projects/*/<id>.jsonl: a worker's session id is its flow id.
pub fn claude_code(claude_home: &Path, session: SessionId) -> Option<PathBuf> {
    let name = format!("{session}.jsonl");
    fs::read_dir(claude_home.join("projects"))
        .ok()?
        .flatten()
        .map(|entry| entry.path().join(&name))
        .find(|file| file.is_file())
}

/// True when Claude Code kept the session's conversation, which `--resume` needs: it writes the
/// transcript only once the first message is sent. A projects folder that cannot be read for
/// another reason than its absence counts as kept, so a passing error never loses a conversation.
pub fn claude_code_kept(claude_home: &Path, session: SessionId) -> bool {
    match fs::read_dir(claude_home.join("projects")) {
        Ok(_) => claude_code(claude_home, session).is_some(),
        Err(error) => error.kind() != ErrorKind::NotFound,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::session_id;

    #[test]
    fn finds_a_transcript_in_any_project_folder() {
        let dir = tempfile::TempDir::new().unwrap();
        let project = dir.path().join("projects/-tmp-repo");
        fs::create_dir_all(&project).unwrap();
        let session = session_id("7f3c");
        fs::write(project.join(format!("{session}.jsonl")), "").unwrap();

        assert_eq!(
            claude_code(dir.path(), session),
            Some(project.join(format!("{session}.jsonl")))
        );
        assert_eq!(claude_code(dir.path(), session_id("nope")), None);
    }

    #[test]
    fn keeps_a_conversation_only_when_its_transcript_exists() {
        let dir = tempfile::TempDir::new().unwrap();
        let session = session_id("kept");
        assert!(!claude_code_kept(dir.path(), session), "no projects folder");

        let project = dir.path().join("projects/-tmp-repo");
        fs::create_dir_all(&project).unwrap();
        assert!(!claude_code_kept(dir.path(), session), "no transcript");

        fs::write(project.join(format!("{session}.jsonl")), "").unwrap();
        assert!(claude_code_kept(dir.path(), session));
    }

    #[test]
    fn keeps_a_conversation_when_the_projects_folder_cannot_be_read() {
        let dir = tempfile::TempDir::new().unwrap();
        fs::write(dir.path().join("projects"), "not a folder").unwrap();
        assert!(claude_code_kept(dir.path(), session_id("unread")));
    }
}
