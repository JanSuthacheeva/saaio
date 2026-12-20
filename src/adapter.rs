//! `Adapter`: a harness's wiring, its instructions and its hook events as flow events

pub mod agy;
mod answer;
pub mod calls;
pub mod claude_code;
pub mod codex;
pub mod status_line;
pub mod transcript;

use std::path::{Path, PathBuf};

use semver::Version;
use serde::Deserialize;
use serde_json::Value;

pub use answer::turn_end;

use crate::default_file::DefaultFile;
use crate::event::EventKind;
use crate::id::SessionId;
use crate::live::Context;
use crate::program_status::{Need, Status};
use crate::workflow::Workflow;

/// The longest text an adapter puts into an event: a question, a reason, a description.
pub const REPORT_TEXT_LIMIT: usize = 200;

/// The note an interrupted turn's Idle carries, in every harness.
pub const INTERRUPTED: &str = "interrupted";

/// What a worker is told about the master, added to its instructions: the master's messages arrive
/// as hook feedback or as a prompt saaio types in, which it would rightly not take as the user's
/// words otherwise.
pub const WORKER_PROMPT: &str = "You run as a worker of saaio, in your own git worktree. The saaio \
master is the agent session that coordinates the workers for the user. Its messages reach you as \
hook feedback or as a prompt that starts with \"message from the saaio master:\"; they answer what \
you asked or pass on what the user said, so act on them as you would on the user's own answer. To \
ask the master or the user something, end your turn with the question.";

/// WORKER_PROMPT, and for a stacked flow which branch its merge request targets.
pub fn worker_prompt(base: Option<&str>) -> String {
    match base {
        Some(base) => format!(
            "{WORKER_PROMPT} Your branch stands on {base}: open your merge request against \
{base} and rebase on it. Push {base} first if the remote lacks it."
        ),
        None => WORKER_PROMPT.to_string(),
    }
}

/// Codex and agy have no Skill tool event; a single SKILL.md read is the phase signal.
const PHASE_PROMPT: &str = "For each workflow skill, read its SKILL.md only when you begin \
working on that skill. Never read workflow skills ahead, even in separate commands. saaio \
observes the SKILL.md read to start the configured phase; a command reading several phase \
skills at once changes no phase.";

/// What a fresh Codex or agy master is asked first, so its first turn runs at once.
pub const MASTER_OPENING: &str = "saaio just started you. Run `saaio status` and say in one line \
what needs the user, if anything.";

/// Where a session's turn stands after a hook event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// It runs a turn (a prompt, a compaction): saaio types nothing into it.
    Began,
    /// It ended its turn at a Stop, and its hook can hand news over (exit 2).
    Ended,
    /// It waits at its prompt with no Stop (an Esc, the end of a compaction); its hook can hand
    /// nothing over.
    Idle,
}

/// Which lines of a file a reader looks for.
pub type LineMatch = dyn Fn(&str) -> bool;

/// Reads the last line of a file that matches; None when there is none or it cannot be read.
pub type LineReader<'a> = dyn Fn(&Path, &LineMatch) -> Option<String> + 'a;

/// Who answers a permission request a hook reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approver {
    /// The user, in the pane.
    User,
    /// A reviewer the harness runs, which answers without the user.
    Reviewer,
}

/// What `saaio hook` hands back to the harness that ran it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Nothing,
    /// News for the session, which goes on with it: a Stop's hand-over.
    News(String),
    /// The session's instructions, at its start.
    Instructions(String),
}

/// How a reply reaches its harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// Nothing printed, exit 0.
    Silent,
    /// The news on stderr, exit 2: Claude Code and Codex.
    Wake(String),
    /// One JSON line on stdout, exit 0: agy.
    Json(String),
}

/// Where the harnesses keep their own files.
#[derive(Debug, Clone, Default)]
pub struct Homes {
    /// Claude Code's: $CLAUDE_CONFIG_DIR, else ~/.claude.
    pub claude: PathBuf,
    /// agy's: ~/.gemini.
    pub gemini: PathBuf,
}

/// A harness saaio observes through its own hooks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(rename_all = "kebab-case")]
pub enum Adapter {
    ClaudeCode,
    Codex,
    Agy,
}

impl Adapter {
    /// "claude-code" -> ClaudeCode, "codex" -> Codex, "agy" -> Agy; None for a name saaio does
    /// not know.
    pub fn named(name: &str) -> Option<Adapter> {
        match name {
            "claude-code" => Some(Adapter::ClaudeCode),
            "codex" => Some(Adapter::Codex),
            "agy" => Some(Adapter::Agy),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Adapter::ClaudeCode => "claude-code",
            Adapter::Codex => "codex",
            Adapter::Agy => "agy",
        }
    }

    /// The arguments that make the harness report to `<flow_exe> hook <name>` and wait for the
    /// master's messages, inserted right after the program in the agent's argv, fresh and resumed;
    /// with `trusted`, Codex and agy trust that folder (else they ask in their pane); with `base`,
    /// the worker is told its merge request targets it. For agy only the trust: its hooks are its
    /// plugin's (`files`), and its SessionStart hook hands the instructions over.
    pub fn wiring(
        self,
        flow_exe: &Path,
        trusted: Option<&Path>,
        base: Option<&str>,
    ) -> Vec<String> {
        let instructions = self.worker_instructions(base);
        match self {
            Adapter::ClaudeCode => vec!["--settings".to_string(), claude_code::settings(flow_exe)]
                .into_iter()
                .chain(self.instruct(&instructions))
                .collect(),
            Adapter::Codex => codex::hooks(flow_exe)
                .into_iter()
                .chain(trusted.map(codex::trusted_folder).unwrap_or_default())
                .chain(self.instruct(&instructions))
                .collect(),
            Adapter::Agy => agy::settings(flow_exe, trusted),
        }
    }

    /// What a worker is told on top of its harness's own instructions: `worker_prompt(base)`,
    /// and for a harness with no Skill tool event when to read a workflow skill.
    pub fn worker_instructions(self, base: Option<&str>) -> String {
        let prompt = worker_prompt(base);
        match self {
            Adapter::ClaudeCode => prompt,
            Adapter::Codex | Adapter::Agy => format!("{prompt} {PHASE_PROMPT}"),
        }
    }

    /// The arguments a resumed worker or master adds after its wiring, so it reads this launch's
    /// instructions: Claude Code's `claude_code::resume_args` for its `version`; nothing for Codex
    /// and agy.
    pub fn resume_wiring(self, version: Option<&Version>) -> Vec<String> {
        match self {
            Adapter::ClaudeCode => claude_code::resume_args(version),
            Adapter::Codex | Adapter::Agy => Vec::new(),
        }
    }

    /// The arguments that make a plain session report to `<flow_exe> hook <name>`: no master
    /// waiter, no worker prompt, since it is the user's own; `trusted` as for `wiring`.
    pub fn plain_wiring(self, flow_exe: &Path, trusted: Option<&Path>) -> Vec<String> {
        match self {
            Adapter::ClaudeCode => vec![
                "--settings".to_string(),
                claude_code::plain_settings(flow_exe),
            ],
            Adapter::Codex => codex::hooks(flow_exe)
                .into_iter()
                .chain(trusted.map(codex::trusted_folder).unwrap_or_default())
                .collect(),
            Adapter::Agy => agy::settings(flow_exe, trusted),
        }
    }

    /// How a prompt calls a skill: "/ship-fix" in Claude Code and agy, "$ship-fix" in Codex.
    pub fn skill_call(self, skill: &str) -> String {
        match self {
            Adapter::ClaudeCode | Adapter::Agy => format!("/{skill}"),
            Adapter::Codex => format!("${skill}"),
        }
    }

    /// The arguments that add `text` to the session's instructions; none for agy, which takes
    /// them from its SessionStart hook.
    pub fn instruct(self, text: &str) -> Vec<String> {
        match self {
            Adapter::ClaudeCode => vec!["--append-system-prompt".to_string(), text.to_string()],
            Adapter::Codex => vec![
                "-c".to_string(),
                format!("developer_instructions={}", codex::toml_string(text)),
            ],
            Adapter::Agy => Vec::new(),
        }
    }

    /// True when the session wakes itself for news (Claude Code: an asyncRewake `saaio wait`); false
    /// when saaio hands news over at its Stop and saaio server types it in (Codex, agy).
    pub fn wakes_itself(self) -> bool {
        match self {
            Adapter::ClaudeCode => true,
            Adapter::Codex | Adapter::Agy => false,
        }
    }

    /// The environment a session with a waiter runs in: Claude Code's wake cap raised to
    /// `claude_code::WAKE_CAP`; nothing for Codex and agy, which wake by typing.
    pub fn waiter_env(self) -> Vec<(String, String)> {
        match self {
            Adapter::ClaudeCode => vec![(
                claude_code::WAKE_CAP_ENV.to_string(),
                claude_code::WAKE_CAP.to_string(),
            )],
            Adapter::Codex | Adapter::Agy => Vec::new(),
        }
    }

    /// The environment the harness's hooks need in every pane, a plain session's too: agy's plugin
    /// runs the binary it names.
    pub fn pane_env(self, flow_exe: &Path) -> Vec<(String, String)> {
        match self {
            Adapter::ClaudeCode | Adapter::Codex => Vec::new(),
            Adapter::Agy => agy::pane_env(flow_exe),
        }
    }

    /// The files the harness needs on disk before it starts, for hooks it takes from no argument:
    /// agy's global plugin.
    pub fn files(self, homes: &Homes) -> Vec<(PathBuf, DefaultFile)> {
        match self {
            Adapter::ClaudeCode | Adapter::Codex => Vec::new(),
            Adapter::Agy => agy::plugin(&homes.gemini),
        }
    }

    /// True when the harness keeps a conversation `session` can resume. Claude Code: its transcript
    /// exists, which it writes only once the first message is sent. Codex: always, since a Codex
    /// session resumes only by the one its hooks recorded at its first turn. agy: its database
    /// exists, since agy opens an empty conversation for one it does not know.
    pub fn conversation(self, homes: &Homes, session: SessionId) -> bool {
        match self {
            Adapter::ClaudeCode => transcript::claude_code_kept(&homes.claude, session),
            Adapter::Codex => true,
            Adapter::Agy => transcript::agy_kept(&homes.gemini, session),
        }
    }

    /// True when only a status report says that the harness ended a running turn with `status`:
    /// Codex's turn that failed; agy's that was interrupted, that failed before its first step or
    /// whose last subagent was denied its call. Claude Code runs a hook on each.
    pub fn ends_unhooked(self, status: Status) -> bool {
        match self {
            Adapter::ClaudeCode => false,
            Adapter::Codex => status == Status::Error,
            Adapter::Agy => matches!(status, Status::Idle | Status::Done | Status::Error),
        }
    }

    /// True when only a status report says that a dialog holds a running turn: agy, which runs no
    /// hook when it asks permission.
    pub fn reports_dialogs(self) -> bool {
        match self {
            Adapter::ClaudeCode | Adapter::Codex => false,
            Adapter::Agy => true,
        }
    }

    /// The master's command line, `argv` being its agent's: right after the program its hooks,
    /// which in the master's pane keep where its turn stands (Claude Code's also arm the
    /// `saaio wait --master` waiter; Codex's record its session and hand news over at Stop) and
    /// its instructions; and,
    /// when it starts `fresh`, an opening prompt for a harness that hears of news only after its
    /// first turn (Codex, agy: before it, the pane may still show a trust prompt, so saaio types
    /// nothing). Resumed, it reads these instructions where its harness's `version` allows it.
    pub fn wire_master(
        self,
        mut argv: Vec<String>,
        flow_exe: &Path,
        instructions: &str,
        fresh: bool,
        version: Option<&Version>,
    ) -> Vec<String> {
        let mut wiring = match self {
            Adapter::ClaudeCode => vec![
                "--settings".to_string(),
                claude_code::master_settings(flow_exe),
            ],
            Adapter::Codex => codex::hooks(flow_exe),
            Adapter::Agy => agy::settings(flow_exe, None),
        };
        wiring.extend(self.instruct(instructions));
        if !fresh {
            wiring.extend(self.resume_wiring(version));
        }
        let at = 1.min(argv.len());
        argv.splice(at..at, wiring);
        if fresh {
            match self {
                Adapter::ClaudeCode => {}
                Adapter::Codex => argv.push(MASTER_OPENING.to_string()),
                // The last -i wins over the empty one the agent's command may hold.
                Adapter::Agy => argv.extend(["-i".to_string(), MASTER_OPENING.to_string()]),
            }
        }
        argv
    }

    /// Where a hook event leaves the session's turn, so the server types only into an idle
    /// session; None for an event that is neither. `last_line` reads the last line that matches
    /// in a file the payload names, for a harness whose payload does not say it all.
    pub fn turn(self, payload: &Value, last_line: &LineReader) -> Option<Turn> {
        match self {
            Adapter::ClaudeCode => claude_code::turn(payload),
            Adapter::Codex => codex::turn(payload),
            Adapter::Agy => agy::turn(payload, last_line),
        }
    }

    /// How this harness takes a hook's reply. Claude Code and Codex wake on news (exit 2) and
    /// read nothing else; agy reads one JSON object from every hook, `{}` when there is nothing
    /// to say.
    pub fn output(self, reply: &Reply) -> Output {
        match (self, reply) {
            (Adapter::Agy, reply) => Output::Json(agy::reply(reply)),
            (Adapter::ClaudeCode | Adapter::Codex, Reply::News(news)) => Output::Wake(news.clone()),
            (Adapter::ClaudeCode | Adapter::Codex, _) => Output::Silent,
        }
    }

    /// True when a report that needs `need` at a session's start holds it there; false for agy's
    /// sign-in, which it reports for a moment at every start while it reads its key. One that lasts
    /// ends as a stalled start.
    pub fn holds_start(self, need: Option<Need>) -> bool {
        !(self == Adapter::Agy && need == Some(Need::Auth))
    }

    /// True when the harness reports it is at its prompt at every start (OSC 7501) and loses what
    /// is typed before: agy.
    pub fn reports_prompt(self) -> bool {
        match self {
            Adapter::ClaudeCode | Adapter::Codex => false,
            Adapter::Agy => true,
        }
    }

    /// The harness's name when it trusts a folder only as saaio tells it at a launch (`wiring`).
    pub fn trusts_worktrees(self) -> Option<&'static str> {
        match self {
            Adapter::ClaudeCode => None,
            Adapter::Codex => Some("Codex"),
            Adapter::Agy => Some("agy"),
        }
    }

    /// The payload is the hook whose reply carries the session's instructions; never for a
    /// harness that takes them as arguments (`instruct`).
    pub fn takes_instructions(self, payload: &Value) -> bool {
        match self {
            Adapter::ClaudeCode | Adapter::Codex => false,
            Adapter::Agy => agy::takes_instructions(payload),
        }
    }

    /// The payload is the hook before a tool call (PreToolUse in every harness).
    pub fn before_tool(self, payload: &Value) -> bool {
        match self {
            Adapter::ClaudeCode | Adapter::Codex => payload["hook_event_name"] == "PreToolUse",
            Adapter::Agy => agy::before_tool(payload),
        }
    }

    /// The shell line of a call to the shell tool (Bash in Claude Code and Codex, run_command in
    /// agy) before it runs; None for any other event or tool.
    pub fn command(self, payload: &Value) -> Option<&str> {
        match self {
            Adapter::ClaudeCode | Adapter::Codex => {
                if !self.before_tool(payload) || payload["tool_name"] != "Bash" {
                    return None;
                }
                payload["tool_input"]["command"].as_str()
            }
            Adapter::Agy => agy::command(payload),
        }
    }

    /// The payload is a tool call that asks the user (Claude Code's AskUserQuestion, agy's
    /// ask_question), so the flow waits on it rather than works.
    pub fn asks(self, payload: &Value) -> bool {
        match self {
            Adapter::ClaudeCode => {
                self.before_tool(payload) && payload["tool_name"] == "AskUserQuestion"
            }
            Adapter::Codex => false,
            Adapter::Agy => agy::asks(payload),
        }
    }

    /// Who answers this payload's permission request: Codex's automatic reviewer when the
    /// rollout's turn routes approvals to it, else the user. `last_line` reads the last line that
    /// matches in a file the payload names; it is called only for a Codex PermissionRequest.
    fn approver(self, payload: &Value, last_line: &LineReader) -> Approver {
        match self {
            Adapter::ClaudeCode | Adapter::Agy => Approver::User,
            Adapter::Codex => codex::approver(payload, last_line),
        }
    }

    /// What the turn that just failed failed on, read from the session's transcript; None when
    /// the harness writes no reason there or the turn's end is not written yet. The server asks
    /// it only for a harness that runs no hook on a failed turn. `last_line` reads
    /// the last line that matches in `transcript`; it is called only for Codex.
    pub fn turn_error(
        self,
        transcript: &Path,
        last_line: impl FnOnce(&Path, &LineMatch) -> Option<String>,
    ) -> Option<String> {
        match self {
            Adapter::ClaudeCode | Adapter::Agy => None,
            Adapter::Codex => codex::turn_error(transcript, last_line),
        }
    }

    /// The session's own tool call this payload begins or ends; None for any other payload and
    /// for a subagent's.
    pub fn call(self, payload: &Value) -> Option<CallEdge> {
        match self {
            Adapter::ClaudeCode => claude_code::live::call(payload),
            Adapter::Codex => codex::live::call(payload),
            Adapter::Agy => agy::live::call(payload),
        }
    }

    /// The session's context use as its transcript stands at this payload; None for a harness
    /// that reports it another way (Claude Code's status line) and when nothing is recorded yet.
    pub fn context(self, payload: &Value, last_line: &LineReader, now: u64) -> Option<Context> {
        match self {
            Adapter::ClaudeCode => None,
            Adapter::Codex => codex::live::context(payload, last_line, now),
            Adapter::Agy => agy::live::context(payload, last_line, now),
        }
    }

    /// The flow events one hook payload means; empty for one that means nothing. A permission
    /// request the reviewer answers waits for no one. `last_line` reads the last line that matches
    /// in a file the payload names: what the payload itself lacks.
    pub fn translate(
        self,
        payload: &Value,
        workflow: &Workflow,
        last_line: &LineReader,
    ) -> Vec<EventKind> {
        match self {
            Adapter::ClaudeCode => claude_code::translate(payload, workflow),
            Adapter::Codex => {
                codex::translate(payload, workflow, self.approver(payload, last_line))
            }
            Adapter::Agy => agy::translate(payload, workflow, last_line),
        }
    }
}

/// The skill a prompt typed as "/name args" names.
pub(crate) fn typed_skill(prompt: &str) -> Option<&str> {
    let first = prompt.split_whitespace().next()?;
    first.strip_prefix('/').filter(|name| !name.is_empty())
}

/// A tool call's edge, as one hook payload tells it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallEdge {
    /// The call `id` began; `text` is how it reads in a row: "running cargo test".
    Began {
        id: String,
        text: String,
    },
    Ended {
        id: String,
    },
}

/// Text cut to REPORT_TEXT_LIMIT chars.
pub fn cut(text: &str) -> String {
    text.chars().take(REPORT_TEXT_LIMIT).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_shell_line_of_a_bash_call_before_it_runs() {
        let fixture = |name: &str| -> Value {
            let path = format!("{}/src/adapter/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
        };
        assert_eq!(
            Adapter::Codex.command(&fixture("codex/pre_bash_skill.json")),
            Some("cat .agents/skills/demo-skill/SKILL.md")
        );
        let mut bash = fixture("claude-code/pre_write.json");
        bash["tool_name"] = "Bash".into();
        bash["tool_input"] = serde_json::json!({ "command": "php artisan test" });
        assert_eq!(Adapter::ClaudeCode.command(&bash), Some("php artisan test"));

        assert_eq!(
            Adapter::ClaudeCode.command(&fixture("claude-code/pre_write.json")),
            None
        );
        assert_eq!(
            Adapter::ClaudeCode.command(&fixture("claude-code/post_bash.json")),
            None
        );
        assert_eq!(
            Adapter::Codex.command(&fixture("codex/post_bash.json")),
            None
        );
    }

    #[test]
    fn reads_the_same_name_from_a_config_file_and_the_command_line() {
        let adapter: Adapter = serde_json::from_value(Value::from("claude-code")).unwrap();

        assert_eq!(adapter, Adapter::ClaudeCode);
        assert_eq!(Adapter::named(adapter.name()), Some(adapter));
    }

    #[test]
    fn knows_claude_code_by_name() {
        assert_eq!(Adapter::named("claude-code"), Some(Adapter::ClaudeCode));
        assert_eq!(Adapter::ClaudeCode.name(), "claude-code");
        assert_eq!(Adapter::named("codex"), Some(Adapter::Codex));
        assert_eq!(Adapter::Codex.name(), "codex");
        assert_eq!(Adapter::named("agy"), Some(Adapter::Agy));
        assert_eq!(Adapter::Agy.name(), "agy");
        let agy: Adapter = serde_json::from_value(Value::from("agy")).unwrap();
        assert_eq!(agy, Adapter::Agy);
        assert_eq!(Adapter::named("pi"), None);
    }

    #[test]
    fn calls_a_skill_as_its_harness_does() {
        assert_eq!(Adapter::ClaudeCode.skill_call("ship-fix"), "/ship-fix");
        assert_eq!(Adapter::Codex.skill_call("ship-fix"), "$ship-fix");
        assert_eq!(Adapter::Agy.skill_call("ship-fix"), "/ship-fix");
    }

    #[test]
    fn tells_a_worker_who_the_flow_master_is() {
        assert!(WORKER_PROMPT.contains("message from the saaio master:"));
        assert!(
            !WORKER_PROMPT.contains("Claude"),
            "the prompt names no harness"
        );
        let wiring =
            Adapter::ClaudeCode.wiring(Path::new("/bin/saaio"), Some(Path::new("/worktree")), None);
        assert_eq!(wiring[0], "--settings");
        assert_eq!(wiring[2..], ["--append-system-prompt", WORKER_PROMPT]);
    }

    #[test]
    fn tells_a_stacked_worker_its_merge_request_targets_its_base() {
        let prompt = worker_prompt(Some("flow/shop-216"));

        assert!(prompt.starts_with(WORKER_PROMPT));
        assert!(
            prompt.ends_with(
                "Your branch stands on flow/shop-216: open your merge request against \
flow/shop-216 and rebase on it. Push flow/shop-216 first if the remote lacks it."
            ),
            "{prompt}"
        );
        assert_eq!(worker_prompt(None), WORKER_PROMPT);
        let exe = Path::new("/bin/saaio");
        let claude = Adapter::ClaudeCode.wiring(exe, None, Some("flow/shop-216"));
        assert_eq!(claude[2..], ["--append-system-prompt", prompt.as_str()]);
        let codex = Adapter::Codex.wiring(exe, None, Some("flow/shop-216"));
        assert_eq!(
            codex[codex.len() - 2..],
            Adapter::Codex.instruct(&format!("{prompt} {PHASE_PROMPT}"))
        );
    }

    #[test]
    fn tells_a_worker_without_a_skill_event_when_to_read_a_workflow_skill() {
        let base = Some("flow/shop-216");

        assert_eq!(
            Adapter::ClaudeCode.worker_instructions(base),
            worker_prompt(base)
        );
        for adapter in [Adapter::Codex, Adapter::Agy] {
            assert_eq!(
                adapter.worker_instructions(base),
                format!("{} {PHASE_PROMPT}", worker_prompt(base))
            );
            assert_eq!(
                adapter.worker_instructions(None),
                format!("{WORKER_PROMPT} {PHASE_PROMPT}")
            );
        }
    }

    #[test]
    fn agy_takes_its_status_line_and_optional_trust_as_settings_and_the_rest_from_its_plugin() {
        let exe = Path::new("/bin/saaio");
        let folder = Path::new("/work \"tree\"");
        let current = semver::Version::new(1, 5, 31);
        let status_line = serde_json::json!({
            "type": "command",
            "command": "'/bin/saaio' statusline agy",
            "enabled": true,
        });

        let worker = Adapter::Agy.wiring(exe, Some(folder), Some("main"));
        assert_eq!(worker[0], "--settings");
        let settings: Value = serde_json::from_str(&worker[1]).unwrap();
        assert_eq!(
            settings,
            serde_json::json!({
                "statusLine": status_line,
                "trustedWorkspaces": ["/work \"tree\""],
            })
        );
        assert_eq!(worker.len(), 2);
        assert_eq!(Adapter::Agy.plain_wiring(exe, Some(folder)), worker);
        let untrusted = Adapter::Agy.wiring(exe, None, None);
        let untrusted_settings: Value = serde_json::from_str(&untrusted[1]).unwrap();
        assert_eq!(
            untrusted_settings,
            serde_json::json!({ "statusLine": status_line })
        );
        assert_eq!(Adapter::Agy.plain_wiring(exe, None), untrusted);
        let none = Vec::<String>::new();
        assert_eq!(Adapter::Agy.resume_wiring(Some(&current)), none);
        assert_eq!(Adapter::Agy.instruct("be brief"), none);
        assert_eq!(Adapter::Agy.waiter_env(), vec![]);
        assert_eq!(
            Adapter::Agy.pane_env(exe),
            [("SAAIO_EXE", "/bin/saaio"), ("ANTIGRAVITY_AGENT", "")]
                .map(|(name, value)| (name.to_string(), value.to_string()))
        );
        assert_eq!(Adapter::Codex.pane_env(exe), vec![]);
        assert!(!Adapter::Agy.wakes_itself());
        assert_eq!(
            Adapter::Agy.turn_error(Path::new("/nowhere"), |_, _| Some("x".to_string())),
            None
        );
    }

    #[test]
    fn opens_a_fresh_agy_master_with_a_first_prompt() {
        let exe = Path::new("/bin/saaio");
        let argv = || vec!["agy".to_string(), "-i=".to_string()];
        let settings = agy::settings(exe, None);

        let mut fresh = vec!["agy".to_string()];
        fresh.extend(settings.clone());
        fresh.extend([
            "-i=".to_string(),
            "-i".to_string(),
            MASTER_OPENING.to_string(),
        ]);
        assert_eq!(
            Adapter::Agy.wire_master(argv(), exe, "md", true, None),
            fresh
        );

        let mut resumed = vec!["agy".to_string()];
        resumed.extend(settings);
        resumed.push("-i=".to_string());
        assert_eq!(
            Adapter::Agy.wire_master(argv(), exe, "md", false, None),
            resumed
        );
    }

    #[test]
    fn reads_agys_tool_calls_through_its_own_keys() {
        let fixture = |name: &str| -> Value {
            let path = format!(
                "{}/src/adapter/fixtures/agy/{name}.json",
                env!("CARGO_MANIFEST_DIR")
            );
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
        };
        let run = fixture("pre_run_command");

        assert!(Adapter::Agy.before_tool(&run));
        assert_eq!(Adapter::Agy.command(&run), Some("echo exit1"));
        assert!(!Adapter::Agy.asks(&run));
        assert!(Adapter::Agy.asks(&fixture("pre_ask_question")));
        assert!(!Adapter::Agy.before_tool(&fixture("post_run_command")));
        assert!(
            !Adapter::ClaudeCode.before_tool(&run),
            "another harness's keys"
        );
    }

    #[test]
    fn claude_code_takes_instructions_on_its_system_prompt() {
        assert_eq!(
            Adapter::ClaudeCode.instruct("be brief"),
            ["--append-system-prompt", "be brief"]
        );
    }

    #[test]
    fn codex_takes_instructions_as_config_and_its_hooks_on_every_launch() {
        let exe = Path::new("/bin/saaio");
        let instructions = Adapter::Codex.instruct("be \"brief\"\nplease");
        assert_eq!(instructions[0], "-c");
        let parsed: toml::Table = toml::from_str(&instructions[1]).unwrap();
        assert_eq!(
            parsed["developer_instructions"].as_str(),
            Some("be \"brief\"\nplease")
        );

        let folder = Path::new("/worktree");
        let worker = Adapter::Codex.wiring(exe, Some(folder), None);
        let worker_prompt: toml::Table = toml::from_str(&worker[worker.len() - 1]).unwrap();
        let prompt = worker_prompt["developer_instructions"].as_str().unwrap();
        assert!(prompt.contains("read its SKILL.md only when you begin working on that skill"));
        assert!(prompt.contains("Never read workflow skills ahead"));
        assert!(!prompt.contains("saaio report phase"));
        assert_eq!(worker[..worker.len() - 4], codex::hooks(exe));
        assert_eq!(
            worker[worker.len() - 4..worker.len() - 2],
            codex::trusted_folder(folder)
        );
        assert_eq!(
            worker[worker.len() - 2..],
            Adapter::Codex.instruct(&format!("{WORKER_PROMPT} {PHASE_PROMPT}"))
        );
        assert_eq!(
            Adapter::Codex.plain_wiring(exe, Some(folder)),
            codex::hooks(exe)
                .into_iter()
                .chain(codex::trusted_folder(folder))
                .collect::<Vec<_>>()
        );
        let untrusted = Adapter::Codex.wiring(exe, None, None);
        assert!(!untrusted.iter().any(|arg| arg.starts_with("projects=")));
        assert_eq!(untrusted.len(), worker.len() - 2);
        assert_eq!(Adapter::Codex.plain_wiring(exe, None), codex::hooks(exe));
        assert!(!Adapter::Codex.wakes_itself());
        assert!(Adapter::ClaudeCode.wakes_itself());
    }

    #[test]
    fn lets_a_claude_code_session_wake_past_its_default_cap() {
        assert_eq!(
            Adapter::ClaudeCode.waiter_env(),
            [(
                "CLAUDE_CODE_STOP_HOOK_BLOCK_CAP".to_string(),
                claude_code::WAKE_CAP.to_string()
            )]
        );
        assert!(
            Adapter::Codex.waiter_env().is_empty(),
            "Codex has no waiter"
        );
    }

    #[test]
    fn only_claude_code_needs_its_system_prompt_record_off_on_resume() {
        let current = semver::Version::new(2, 1, 340);
        assert_eq!(
            Adapter::ClaudeCode.resume_wiring(Some(&current)),
            ["--system-prompt-snapshot", "off"]
        );
        assert_eq!(
            Adapter::Codex.resume_wiring(Some(&current)),
            Vec::<String>::new()
        );
    }

    #[test]
    fn wires_each_master_its_own_way() {
        let exe = Path::new("/bin/saaio");
        let argv = || vec!["agent".to_string(), "-n".to_string(), "master".to_string()];

        let current = semver::Version::new(2, 1, 340);
        let claude = Adapter::ClaudeCode.wire_master(argv(), exe, "md", true, Some(&current));
        assert_eq!(
            claude,
            [
                "agent",
                "--settings",
                &claude_code::master_settings(exe),
                "--append-system-prompt",
                "md",
                "-n",
                "master"
            ]
        );

        let resumed = Adapter::ClaudeCode.wire_master(argv(), exe, "md", false, Some(&current));
        assert_eq!(
            resumed[3..7],
            [
                "--append-system-prompt",
                "md",
                "--system-prompt-snapshot",
                "off"
            ],
            "a resumed master reads this launch's instructions"
        );
        let old = semver::Version::new(2, 1, 256);
        let unknown = Adapter::ClaudeCode.wire_master(argv(), exe, "md", false, Some(&old));
        assert_eq!(unknown, claude, "a Claude Code without the flag");

        let fresh = Adapter::Codex.wire_master(argv(), exe, "md", true, Some(&current));
        let hooks = codex::hooks(exe);
        assert_eq!(fresh[1..=hooks.len()], hooks[..]);
        assert_eq!(fresh.last().map(String::as_str), Some(MASTER_OPENING));
        let resumed = Adapter::Codex.wire_master(argv(), exe, "md", false, Some(&current));
        assert_eq!(resumed.last().map(String::as_str), Some("master"));
    }

    #[test]
    fn reads_where_a_codex_turn_stands() {
        let event = |name: &str| serde_json::json!({ "hook_event_name": name });

        assert_eq!(
            Adapter::Codex.turn(&event("UserPromptSubmit"), &|_, _| None),
            Some(Turn::Began)
        );
        assert_eq!(
            Adapter::Codex.turn(&event("Stop"), &|_, _| None),
            Some(Turn::Ended)
        );
        assert_eq!(
            Adapter::Codex.turn(&event("Interrupt"), &|_, _| None),
            Some(Turn::Idle)
        );
        assert_eq!(
            Adapter::Codex.turn(&event("PreCompact"), &|_, _| None),
            Some(Turn::Began)
        );
        assert_eq!(
            Adapter::Codex.turn(&event("PostCompact"), &|_, _| None),
            Some(Turn::Idle),
            "no Stop follows a compaction"
        );
        assert_eq!(
            Adapter::Codex.turn(&event("PreToolUse"), &|_, _| None),
            None
        );
        let subagent = serde_json::json!({ "hook_event_name": "Stop", "agent_id": "01a1" });
        assert_eq!(
            Adapter::Codex.turn(&subagent, &|_, _| None),
            None,
            "a subagent's turn is not the session's"
        );
        assert_eq!(
            Adapter::ClaudeCode.turn(&event("Stop"), &|_, _| None),
            Some(Turn::Ended)
        );
    }

    #[test]
    fn asks_the_transcript_who_answers_a_codex_permission_request() {
        let fixture = |name: &str| -> String {
            let path = format!(
                "{}/src/adapter/fixtures/codex/{name}",
                env!("CARGO_MANIFEST_DIR")
            );
            std::fs::read_to_string(path).unwrap()
        };
        let payload: Value =
            serde_json::from_str(&fixture("permission_bash_reviewed.json")).unwrap();
        let rollout = fixture("rollout_auto_review.jsonl");
        let reviewed = |_: &Path, matches: &LineMatch| {
            rollout
                .lines()
                .rev()
                .find(|line| matches(line))
                .map(str::to_string)
        };
        let waits = |kinds: Vec<EventKind>| {
            kinds
                .iter()
                .any(|kind| matches!(kind, EventKind::PermissionPending { .. }))
        };

        let workflow = Workflow::builtin();
        assert!(!waits(
            Adapter::Codex.translate(&payload, &workflow, &reviewed)
        ));
        assert!(waits(Adapter::Codex.translate(
            &payload,
            &workflow,
            &|_, _| None
        )));
    }

    #[test]
    fn knows_the_hook_before_a_tool_call() {
        let event =
            |name: &str| serde_json::json!({ "hook_event_name": name, "tool_name": "Bash" });

        for adapter in [Adapter::ClaudeCode, Adapter::Codex] {
            assert!(adapter.before_tool(&event("PreToolUse")));
            for other in [
                "PostToolUse",
                "UserPromptSubmit",
                "PermissionRequest",
                "Stop",
            ] {
                assert!(!adapter.before_tool(&event(other)), "{other}");
            }
        }
    }

    #[test]
    fn only_a_tool_call_that_asks_the_user_asks() {
        let ask =
            serde_json::json!({"hook_event_name": "PreToolUse", "tool_name": "AskUserQuestion"});
        let bash = serde_json::json!({"hook_event_name": "PreToolUse", "tool_name": "Bash"});
        let permission = serde_json::json!({"hook_event_name": "PermissionRequest", "tool_name": "AskUserQuestion"});

        assert!(Adapter::ClaudeCode.asks(&ask));
        assert!(!Adapter::ClaudeCode.asks(&bash));
        assert!(!Adapter::ClaudeCode.asks(&permission));
        assert!(!Adapter::Codex.asks(&ask));
    }

    #[test]
    fn only_codex_and_agy_end_turns_without_a_hook() {
        let ends = |adapter: Adapter| {
            [
                Status::Idle,
                Status::Working,
                Status::Blocked,
                Status::Done,
                Status::Error,
            ]
            .map(|status| adapter.ends_unhooked(status))
        };
        assert_eq!(ends(Adapter::ClaudeCode), [false; 5]);
        assert_eq!(ends(Adapter::Codex), [false, false, false, false, true]);
        assert_eq!(ends(Adapter::Agy), [true, false, false, true, true]);
    }

    #[test]
    fn only_agys_dialogs_show_in_its_reports_alone() {
        assert!(Adapter::Agy.reports_dialogs());
        assert!(!Adapter::ClaudeCode.reports_dialogs());
        assert!(!Adapter::Codex.reports_dialogs());
    }

    #[test]
    fn claude_code_and_codex_wake_on_news_and_print_nothing_else() {
        for adapter in [Adapter::ClaudeCode, Adapter::Codex] {
            assert_eq!(
                adapter.output(&Reply::News("the master says go".to_string())),
                Output::Wake("the master says go".to_string())
            );
            assert_eq!(adapter.output(&Reply::Nothing), Output::Silent);
            assert_eq!(
                adapter.output(&Reply::Instructions("be brief".to_string())),
                Output::Silent
            );
            assert!(
                !adapter
                    .takes_instructions(&serde_json::json!({ "hook_event_name": "SessionStart" }))
            );
        }
    }

    #[test]
    fn agy_reads_json_from_every_hook() {
        for reply in [
            Reply::Nothing,
            Reply::News("go on".to_string()),
            Reply::Instructions("be brief".to_string()),
        ] {
            let Output::Json(line) = Adapter::Agy.output(&reply) else {
                panic!("{reply:?}");
            };
            assert_eq!(line, agy::reply(&reply));
        }
        let start = serde_json::json!({
            "hookEventName": "SessionStart",
            "conversationId": "a",
            "rootConversationId": "a",
        });
        assert!(Adapter::Agy.takes_instructions(&start));
    }

    #[test]
    fn cuts_long_texts_on_characters() {
        let long = "界".repeat(REPORT_TEXT_LIMIT + 5);

        assert_eq!(cut(&long).chars().count(), REPORT_TEXT_LIMIT);
        assert_eq!(cut("short"), "short");
    }
}
