// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Tests of the whole session (app side against helper side) without
//! elevation: over in-memory streams, and on Windows over a real pipe in
//! one process with the "is elevated" check stood in for. No UAC prompt.

use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use serde_json::{Value, json};

use super::allowlist::TEST_ADMIN_KIND;
use super::helper::{HelperConfig, HelperExit, serve};
use super::protocol::{Frame, PROTOCOL_VERSION, read_frame, write_frame};
use super::session::PipeSession;
use super::test_kind;
use super::verify::{NONCE_LEN, nonce_hash, to_hex};
use crate::error::ToolError;
use crate::exec::ElevatedSession;
use crate::plan::{Plan, PlanDraft, Step, Undoable};
use crate::policy::PathPolicy;
use crate::registry::ToolRegistry;
use crate::step::StepHandler;
use crate::tool::{Risk, Source, Tier, Tool, ToolCtx, ToolOutcome, ToolSpec};

/// The admin test tool (Change, needs admin).
pub(crate) const ADMIN_TOOL: &str = test_kind::TOOL;
/// A Command tool that claims admin.
pub(crate) const COMMAND_TOOL: &str = "test_command";
/// A Change tool without admin.
pub(crate) const PLAIN_TOOL: &str = "test_plain";

struct NamedTool(ToolSpec);

impl Tool for NamedTool {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }
    fn call(&self, _: &ToolCtx, _: Value) -> Result<ToolOutcome, ToolError> {
        Err(ToolError::Failed("not called in these tests".into()))
    }
}

fn named(name: &str, tier: Tier, needs_admin: bool) -> Arc<dyn Tool> {
    Arc::new(NamedTool(ToolSpec {
        name: name.into(),
        title: name.into(),
        description: "test".into(),
        input_schema: json!({ "type": "object" }),
        tier,
        needs_admin,
        network: false,
    }))
}

/// Handles a kind without admin, and command kinds that claim admin.
struct Kind(&'static str, bool);

impl StepHandler for Kind {
    fn kind(&self) -> &'static str {
        self.0
    }
    fn needs_admin(&self, _: &Step) -> bool {
        self.1
    }
    fn run(&self, _: &ToolCtx, _: &Step) -> Result<Value, ToolError> {
        panic!("{} must never run in the helper", self.0)
    }
    fn undo(&self, _: &ToolCtx, _: &Step, _: &Value) -> Result<(), ToolError> {
        panic!("{} must never be undone in the helper", self.0)
    }
}

/// The admin test tool and kind, a plain kind, command kinds that claim
/// admin, a Command tool and a plain tool.
pub(crate) fn registry() -> ToolRegistry {
    let mut r = ToolRegistry::new();
    test_kind::register(&mut r).unwrap();
    r.register_tool(named(COMMAND_TOOL, Tier::Command, true))
        .unwrap();
    r.register_tool(named(PLAIN_TOOL, Tier::Change, false))
        .unwrap();
    r.register_step(Arc::new(Kind("test.plain", false)))
        .unwrap();
    r.register_step(Arc::new(Kind("projects.run_check", true)))
        .unwrap();
    r.register_step(Arc::new(Kind("shell.run_command", true)))
        .unwrap();
    r.register_step(Arc::new(Kind("system.format_disk", true)))
        .unwrap();
    r
}

/// A plan of `tool` with one step per kind (text "hi"), marked admin.
pub(crate) fn plan_with(tool: &str, kinds: &[&str]) -> Plan {
    let steps = kinds
        .iter()
        .enumerate()
        .map(|(i, kind)| Step {
            index: i as u32,
            kind: (*kind).into(),
            params: json!({ "text": "hi" }),
            describe: format!("step {i}"),
            risk: Risk::High,
            undoable: true,
        })
        .collect();
    let draft = PlanDraft {
        summary: "test".into(),
        steps,
        fingerprints: vec![],
        needs_admin: true,
        undoable: Undoable::Yes,
    };
    Plan::new(
        draft,
        Source::External {
            client: "test".into(),
        },
        tool,
        Value::Null,
        1_000,
    )
    .unwrap()
}

/// The admin test plan: one `test.admin_echo` step.
pub(crate) fn admin_plan() -> Plan {
    plan_with(ADMIN_TOOL, &[TEST_ADMIN_KIND])
}

const NONCE: [u8; NONCE_LEN] = [42; NONCE_LEN];

fn config() -> HelperConfig {
    HelperConfig {
        registry: Arc::new(registry()),
        policy: Ok(Arc::new(PathPolicy::default())),
        nonce_hash: nonce_hash(&NONCE),
        clock: Arc::new(|| 5_000),
    }
}

fn hello() -> Frame {
    Frame::Hello {
        version: PROTOCOL_VERSION,
        nonce: to_hex(&NONCE),
    }
}

fn request(plan: Plan, steps: Vec<u32>) -> Frame {
    Frame::Plan {
        plan: Box::new(plan),
        steps,
    }
}

/// Input prepared up front, output collected: one side of a session.
struct Scripted {
    input: io::Cursor<Vec<u8>>,
    output: Vec<u8>,
}

impl Scripted {
    fn new(frames: &[Frame]) -> Self {
        let mut input = Vec::new();
        for frame in frames {
            write_frame(&mut input, frame).unwrap();
        }
        Self {
            input: io::Cursor::new(input),
            output: Vec::new(),
        }
    }

    fn replies(&self) -> Vec<Frame> {
        let mut out = self.output.as_slice();
        let mut frames = Vec::new();
        while let Ok(frame) = read_frame(&mut out) {
            frames.push(frame);
        }
        frames
    }
}

impl Read for Scripted {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.input.read(buf)
    }
}

impl Write for Scripted {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.output.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Runs the helper on `frames`; returns its exit and its replies.
fn helper_on(frames: &[Frame]) -> (HelperExit, Vec<Frame>) {
    let mut conn = Scripted::new(frames);
    let exit = serve(&mut conn, &config());
    (exit, conn.replies())
}

fn error_text(frames: &[Frame]) -> String {
    match frames.last() {
        Some(Frame::Error { message }) => message.clone(),
        other => panic!("expected an error, got {other:?}"),
    }
}

#[test]
fn a_whole_session_runs_and_undoes_the_step() {
    let (exit, replies) = helper_on(&[
        hello(),
        request(admin_plan(), vec![0]),
        Frame::Run { index: 0 },
        Frame::Undo {
            index: 0,
            journal: json!({ "echo": "hi" }),
        },
        Frame::Bye,
    ]);
    assert_eq!(exit, HelperExit::Done);
    assert_eq!(replies[0], Frame::Ready { steps: vec![0] });
    match &replies[1] {
        Frame::StepResult {
            index: 0,
            ok: true,
            journal,
            error: None,
        } => assert_eq!(journal["echo"], "hi"),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        replies[2],
        Frame::StepResult {
            index: 0,
            ok: true,
            journal: Value::Null,
            error: None
        }
    );
    assert_eq!(replies.len(), 3);
}

#[test]
fn a_wrong_nonce_or_version_ends_the_session() {
    let (exit, replies) = helper_on(&[
        Frame::Hello {
            version: PROTOCOL_VERSION,
            nonce: to_hex(&[1; NONCE_LEN]),
        },
        request(admin_plan(), vec![0]),
    ]);
    assert_eq!(exit, HelperExit::Handshake);
    assert!(error_text(&replies).contains("not started for this connection"));
    assert_eq!(replies.len(), 1);

    // The hash itself, as someone who read the command line would send it.
    let (exit, _) = helper_on(&[Frame::Hello {
        version: PROTOCOL_VERSION,
        nonce: nonce_hash(&NONCE),
    }]);
    assert_eq!(exit, HelperExit::Handshake);

    let (exit, replies) = helper_on(&[
        Frame::Hello {
            version: PROTOCOL_VERSION + 1,
            nonce: to_hex(&NONCE),
        },
        request(admin_plan(), vec![0]),
    ]);
    assert_eq!(exit, HelperExit::Handshake);
    assert!(error_text(&replies).contains("protocol version"));
}

#[test]
fn frames_out_of_turn_end_the_session() {
    // The plan before the hello.
    let (exit, _) = helper_on(&[request(admin_plan(), vec![0])]);
    assert_eq!(exit, HelperExit::Protocol);
    // A step before the plan.
    let (exit, _) = helper_on(&[hello(), Frame::Run { index: 0 }]);
    assert_eq!(exit, HelperExit::Protocol);
    // A helper-only frame from the app.
    let (exit, _) = helper_on(&[
        hello(),
        request(admin_plan(), vec![0]),
        Frame::Ready { steps: vec![0] },
    ]);
    assert_eq!(exit, HelperExit::Protocol);
    // Closed without bye.
    let (exit, _) = helper_on(&[hello(), request(admin_plan(), vec![0])]);
    assert_eq!(exit, HelperExit::Disconnected);
    // Garbage instead of a frame.
    let mut conn = Scripted::new(&[hello()]);
    conn.input
        .get_mut()
        .extend_from_slice(&[3, 0, 0, 0, b'{', b'{', b'{']);
    assert_eq!(serve(&mut conn, &config()), HelperExit::Protocol);
}

#[test]
fn a_tampered_plan_is_refused() {
    let mut plan = admin_plan();
    plan.steps[0].params = json!({ "text": "something the user never saw" });
    let (exit, replies) = helper_on(&[hello(), request(plan, vec![0]), Frame::Run { index: 0 }]);
    assert_eq!(exit, HelperExit::Refused);
    assert!(error_text(&replies).contains("not the one you approved"));
    assert_eq!(replies.len(), 1);
}

#[test]
fn non_admin_command_and_unknown_steps_are_refused() {
    for (tool, kind) in [
        (ADMIN_TOOL, "test.plain"),
        (ADMIN_TOOL, "projects.run_check"),
        (ADMIN_TOOL, "shell.run_command"),
        (ADMIN_TOOL, "system.format_disk"),
        (ADMIN_TOOL, "test.never_registered"),
        (COMMAND_TOOL, TEST_ADMIN_KIND),
        (PLAIN_TOOL, TEST_ADMIN_KIND),
    ] {
        let (exit, replies) = helper_on(&[
            hello(),
            request(plan_with(tool, &[kind]), vec![0]),
            Frame::Run { index: 0 },
        ]);
        assert_eq!(exit, HelperExit::Refused, "{tool} {kind}");
        assert_eq!(replies.len(), 1, "{tool} {kind}");
        error_text(&replies);
    }
}

#[test]
fn only_accepted_steps_run_and_only_once() {
    // Step 1 (a plain step) was not asked for; sending it anyway is refused.
    let plan = plan_with(ADMIN_TOOL, &[TEST_ADMIN_KIND, "test.plain"]);
    let (exit, replies) = helper_on(&[hello(), request(plan, vec![0]), Frame::Run { index: 1 }]);
    assert_eq!(exit, HelperExit::Refused);
    assert!(error_text(&replies).contains("not accepted"));

    let (exit, replies) = helper_on(&[
        hello(),
        request(admin_plan(), vec![0]),
        Frame::Run { index: 0 },
        Frame::Run { index: 0 },
    ]);
    assert_eq!(exit, HelperExit::Refused);
    assert!(error_text(&replies).contains("already ran"));
}

#[test]
fn a_missing_policy_refuses_the_plan() {
    let mut conn = Scripted::new(&[hello(), request(admin_plan(), vec![0])]);
    let mut config = config();
    config.policy = Err("The app's settings could not be read.".into());
    assert_eq!(serve(&mut conn, &config), HelperExit::Refused);
    assert!(error_text(&conn.replies()).contains("settings"));
}

#[test]
fn changed_fingerprints_fail_the_step() {
    let dir = std::env::temp_dir().join(format!("core-agents-elevated-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a.txt");
    std::fs::write(&file, "one").unwrap();
    let mut plan = admin_plan();
    plan.steps[0].params = json!({ "text": "hi", "path": file });
    plan.fingerprints = vec![crate::Fingerprint::take(&file).unwrap()];
    plan.hash = plan.compute_hash().unwrap();
    std::fs::write(&file, "changed, longer").unwrap();
    let (exit, replies) = helper_on(&[
        hello(),
        request(plan, vec![0]),
        Frame::Run { index: 0 },
        Frame::Bye,
    ]);
    assert_eq!(exit, HelperExit::Done);
    match &replies[1] {
        Frame::StepResult {
            ok: false, error, ..
        } => assert!(
            error
                .as_deref()
                .unwrap()
                .contains("changed since you approved")
        ),
        other => panic!("{other:?}"),
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn step_failures_are_results_not_the_end() {
    let mut plan = admin_plan();
    plan.steps[0].params = json!({ "text": "fail" });
    plan.hash = plan.compute_hash().unwrap();
    let (exit, replies) = helper_on(&[
        hello(),
        request(plan, vec![0]),
        Frame::Run { index: 0 },
        Frame::Undo {
            index: 0,
            journal: json!({ "echo": "other" }),
        },
        Frame::Bye,
    ]);
    assert_eq!(exit, HelperExit::Done);
    assert!(matches!(&replies[1], Frame::StepResult { ok: false, .. }));
    assert!(matches!(&replies[2], Frame::StepResult { ok: false, .. }));
}

/// One end of an in-memory duplex stream.
struct End {
    tx: Sender<Vec<u8>>,
    rx: Receiver<Vec<u8>>,
    pending: Vec<u8>,
}

fn duplex() -> (End, End) {
    let (a_tx, b_rx) = channel();
    let (b_tx, a_rx) = channel();
    (
        End {
            tx: a_tx,
            rx: a_rx,
            pending: Vec::new(),
        },
        End {
            tx: b_tx,
            rx: b_rx,
            pending: Vec::new(),
        },
    )
}

impl Read for End {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pending.is_empty() {
            match self.rx.recv() {
                Ok(bytes) => self.pending = bytes,
                Err(_) => return Ok(0),
            }
        }
        let n = buf.len().min(self.pending.len());
        buf[..n].copy_from_slice(&self.pending[..n]);
        self.pending.drain(..n);
        Ok(n)
    }
}

impl Write for End {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tx
            .send(buf.to_vec())
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn the_app_session_talks_to_the_helper() {
    let (app, mut helper) = duplex();
    let worker = std::thread::spawn(move || serve(&mut helper, &config()));
    let plan = admin_plan();
    let mut session = PipeSession::start(app, &NONCE, &plan, &[0]).unwrap();
    let journal = session.run_step(&plan.steps[0]).unwrap();
    assert_eq!(journal["echo"], "hi");
    session.undo_step(&plan.steps[0], &journal).unwrap();
    // A step that was not handed over is refused on the app side already.
    let other = plan_with(ADMIN_TOOL, &[TEST_ADMIN_KIND, TEST_ADMIN_KIND]);
    assert!(session.run_step(&other.steps[1]).is_err());
    drop(session);
    assert_eq!(worker.join().unwrap(), HelperExit::Done);
}

#[test]
fn the_app_session_reports_refusals_readably() {
    let (app, mut helper) = duplex();
    let worker = std::thread::spawn(move || serve(&mut helper, &config()));
    let plan = plan_with(COMMAND_TOOL, &[TEST_ADMIN_KIND]);
    let err = PipeSession::start(app, &NONCE, &plan, &[0])
        .unwrap_err()
        .to_string();
    assert!(err.contains("refused the plan"), "{err}");
    assert_eq!(worker.join().unwrap(), HelperExit::Refused);

    // A wrong nonce.
    let (app, mut helper) = duplex();
    let worker = std::thread::spawn(move || serve(&mut helper, &config()));
    let err = PipeSession::start(app, &[0; NONCE_LEN], &admin_plan(), &[0])
        .unwrap_err()
        .to_string();
    assert!(err.contains("not started for this connection"), "{err}");
    assert_eq!(worker.join().unwrap(), HelperExit::Handshake);
}

#[test]
fn a_helper_that_breaks_off_fails_the_rest_of_the_plan() {
    let (app, mut helper) = duplex();
    let worker = std::thread::spawn(move || {
        // Accepts, then answers the first step with an error frame.
        let _ = read_frame(&mut helper);
        let _ = read_frame(&mut helper);
        write_frame(&mut helper, &Frame::Ready { steps: vec![0] }).unwrap();
        let _ = read_frame(&mut helper);
        write_frame(
            &mut helper,
            &Frame::Error {
                message: "gone".into(),
            },
        )
        .unwrap();
    });
    let plan = admin_plan();
    let mut session = PipeSession::start(app, &NONCE, &plan, &[0]).unwrap();
    let err = session.run_step(&plan.steps[0]).unwrap_err().to_string();
    assert!(err.contains("gone"), "{err}");
    let err = session.run_step(&plan.steps[0]).unwrap_err().to_string();
    assert!(err.contains("stopped"), "{err}");
    worker.join().unwrap();
}

#[test]
fn an_app_session_refuses_a_helper_that_accepts_other_steps() {
    let (app, mut helper) = duplex();
    let worker = std::thread::spawn(move || {
        let _ = read_frame(&mut helper);
        let _ = read_frame(&mut helper);
        write_frame(&mut helper, &Frame::Ready { steps: vec![0, 1] }).unwrap();
    });
    assert!(PipeSession::start(app, &NONCE, &admin_plan(), &[0]).is_err());
    worker.join().unwrap();
}

#[cfg(windows)]
mod pipe {
    use std::sync::Mutex;
    use std::thread::JoinHandle;
    use std::time::Duration;

    use super::*;
    use crate::elevated::pipe::{
        ClientCheck, HelperLauncher, Launched, Pipe, PipeElevatedRunner, connect, create_server,
        is_pipe_name, new_pipe_name, own_info, parent_pid, process_info,
    };
    use crate::elevated::verify::{nonce_matches, verify_client};
    use crate::exec::ElevatedRunner;

    /// Starts the helper's session in a thread of this process (no runas).
    #[derive(Default)]
    struct ThreadLauncher {
        worker: Mutex<Option<JoinHandle<HelperExit>>>,
        /// Start nothing (to test the connect timeout).
        idle: bool,
    }

    impl HelperLauncher for ThreadLauncher {
        fn launch(&self, pipe: &str, hash: &str) -> Result<Launched, ToolError> {
            if !self.idle {
                let (pipe, hash) = (pipe.to_owned(), hash.to_owned());
                let worker = std::thread::spawn(move || {
                    let mut conn = connect(&pipe).expect("connect");
                    let mut config = config();
                    config.nonce_hash = hash;
                    serve(&mut conn, &config)
                });
                *self.worker.lock().unwrap() = Some(worker);
            }
            Ok(Launched {
                pid: std::process::id(),
                process: None,
            })
        }
    }

    impl ThreadLauncher {
        fn exit(&self) -> HelperExit {
            self.worker.lock().unwrap().take().unwrap().join().unwrap()
        }
    }

    /// The real client check, except that this test process stands in as
    /// elevated (`elevated: true` is the only thing faked).
    struct FakeElevated;

    impl ClientCheck for FakeElevated {
        fn check(&self, pipe: &Pipe, launched: u32) -> Result<(), String> {
            let pid = pipe.client_pid().map_err(|e| e.to_string())?;
            let mut client = process_info(pid).map_err(|e| e.to_string())?;
            client.elevated = true;
            let me = own_info().map_err(|e| e.to_string())?;
            verify_client(launched, &me, &client)
        }
    }

    /// The real client check: this test process is not elevated.
    struct RealCheck;

    impl ClientCheck for RealCheck {
        fn check(&self, pipe: &Pipe, launched: u32) -> Result<(), String> {
            crate::elevated::pipe::ProcessClientCheck.check(pipe, launched)
        }
    }

    /// Shares a launcher between the runner and the test.
    struct Shared(Arc<ThreadLauncher>);

    impl HelperLauncher for Shared {
        fn launch(&self, pipe: &str, hash: &str) -> Result<Launched, ToolError> {
            self.0.launch(pipe, hash)
        }
    }

    fn runner(launcher: &Arc<ThreadLauncher>, check: Box<dyn ClientCheck>) -> PipeElevatedRunner {
        PipeElevatedRunner::with_parts(
            Arc::new(registry()),
            Box::new(Shared(Arc::clone(launcher))),
            check,
            Duration::from_secs(10),
        )
    }

    /// The error of opening a session for `plan`.
    fn open_err(runner: &PipeElevatedRunner, plan: &Plan) -> String {
        match runner.open(plan) {
            Ok(_) => panic!("the session opened"),
            Err(err) => err.to_string(),
        }
    }

    #[test]
    fn a_session_over_a_real_pipe() {
        let launcher = Arc::new(ThreadLauncher::default());
        let runner = runner(&launcher, Box::new(FakeElevated));
        let plan = admin_plan();
        let mut session = runner.open(&plan).unwrap();
        let journal = session.run_step(&plan.steps[0]).unwrap();
        assert_eq!(journal["echo"], "hi");
        assert_eq!(journal["pid"], std::process::id());
        session.undo_step(&plan.steps[0], &journal).unwrap();
        drop(session);
        assert_eq!(launcher.exit(), HelperExit::Done);
    }

    #[test]
    fn a_client_that_is_not_elevated_gets_nothing() {
        if core_system::elevation::is_elevated() {
            return; // The check would pass when the tests run elevated.
        }
        let launcher = Arc::new(ThreadLauncher::default());
        let runner = runner(&launcher, Box::new(RealCheck));
        let err = open_err(&runner, &admin_plan());
        assert!(err.contains("Nothing was sent"), "{err}");
        assert!(err.contains("administrator rights"), "{err}");
        // The helper saw the pipe close before any hello.
        assert_eq!(launcher.exit(), HelperExit::Disconnected);
    }

    #[test]
    fn a_client_other_than_the_launched_process_gets_nothing() {
        struct WrongPid(Arc<ThreadLauncher>);
        impl HelperLauncher for WrongPid {
            fn launch(&self, pipe: &str, hash: &str) -> Result<Launched, ToolError> {
                let mut launched = self.0.launch(pipe, hash)?;
                launched.pid = launched.pid.wrapping_add(4);
                Ok(launched)
            }
        }
        let launcher = Arc::new(ThreadLauncher::default());
        let runner = PipeElevatedRunner::with_parts(
            Arc::new(registry()),
            Box::new(WrongPid(Arc::clone(&launcher))),
            Box::new(FakeElevated),
            Duration::from_secs(10),
        );
        let err = open_err(&runner, &admin_plan());
        assert!(err.contains("different program"), "{err}");
        assert_eq!(launcher.exit(), HelperExit::Disconnected);
    }

    #[test]
    fn no_client_times_out() {
        let launcher = Arc::new(ThreadLauncher {
            idle: true,
            ..ThreadLauncher::default()
        });
        let runner = PipeElevatedRunner::with_parts(
            Arc::new(registry()),
            Box::new(Shared(Arc::clone(&launcher))),
            Box::new(FakeElevated),
            Duration::from_millis(200),
        );
        let err = open_err(&runner, &admin_plan());
        assert!(err.contains("didn't connect"), "{err}");
    }

    #[test]
    fn a_refused_plan_starts_no_helper() {
        let launcher = Arc::new(ThreadLauncher::default());
        let runner = runner(&launcher, Box::new(FakeElevated));
        let err = open_err(&runner, &plan_with(COMMAND_TOOL, &[TEST_ADMIN_KIND]));
        assert!(err.contains("command"), "{err}");
        assert!(launcher.worker.lock().unwrap().is_none());
        // A plan with no admin step at all.
        assert!(
            runner
                .open(&plan_with(ADMIN_TOOL, &["test.plain"]))
                .is_err()
        );
        assert!(launcher.worker.lock().unwrap().is_none());
    }

    #[test]
    fn a_pipe_name_can_be_created_once() {
        let name = new_pipe_name().unwrap();
        assert!(is_pipe_name(&name), "{name}");
        let _first = create_server(&name).unwrap();
        // FILE_FLAG_FIRST_PIPE_INSTANCE: a second server (a squatter, or a
        // second instance) is refused.
        assert!(create_server(&name).is_err());
    }

    #[test]
    fn pipe_names_are_strict() {
        assert!(!is_pipe_name(r"\\.\pipe\utility-agent-"));
        assert!(!is_pipe_name(
            r"\\.\pipe\other-0123456789abcdef0123456789abcdef"
        ));
        assert!(!is_pipe_name(
            r"\\.\pipe\utility-agent-0123456789ABCDEF0123456789ABCDEF"
        ));
        assert!(!is_pipe_name(
            r"\\server\pipe\utility-agent-0123456789abcdef0123456789abcdef"
        ));
        assert!(is_pipe_name(
            r"\\.\pipe\utility-agent-0123456789abcdef0123456789abcdef"
        ));
        assert_ne!(new_pipe_name().unwrap(), new_pipe_name().unwrap());
    }

    #[test]
    fn process_facts_of_this_process() {
        let me = own_info().unwrap();
        assert_eq!(me.pid, std::process::id());
        assert!(crate::elevated::verify::same_image(
            &me.image,
            &std::env::current_exe().unwrap()
        ));
        assert!(me.user_sid.starts_with("S-1-"), "{}", me.user_sid);
        assert_eq!(me.elevated, core_system::elevation::is_elevated());
        assert_ne!(parent_pid().unwrap(), me.pid);
    }

    #[test]
    fn the_helper_entry_refuses_bad_arguments_and_no_elevation() {
        use crate::elevated::pipe::{HelperSetup, run_helper};
        let setup = || HelperSetup {
            registry: Arc::new(registry()),
            settings_path: std::env::temp_dir().join("no-such-settings.json"),
            extra_denied: vec![],
        };
        assert_eq!(run_helper(&[], setup()), HelperExit::BadArguments);
        let hash = nonce_hash(&NONCE);
        assert!(nonce_matches(&to_hex(&NONCE), &hash));
        assert_eq!(
            run_helper(&["pipe".into(), hash.clone()], setup()),
            HelperExit::BadArguments
        );
        let name = new_pipe_name().unwrap();
        assert_eq!(
            run_helper(&[name.clone(), "12".into()], setup()),
            HelperExit::BadArguments
        );
        if !core_system::elevation::is_elevated() {
            assert_eq!(run_helper(&[name, hash], setup()), HelperExit::NotElevated);
        }
    }
}
