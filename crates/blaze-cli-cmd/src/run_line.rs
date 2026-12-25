//! Human-facing build progress. Machine views never instantiate a terminal renderer.

use std::collections::BTreeMap;
use std::fmt::{self, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use blaze_cli_core::env::{EnvError, env_var};
use blaze_cli_core::status::{
    Command, DashboardSnapshot, RunStatus, RunStatusOpts, Step, Unwatched, Watch,
};
use blaze_cli_core::telemetry::{ActiveTelemetryGuard, BuildPhase, BuildTelemetry};
use blaze_report::frame::Choice;
use blaze_report::frame::plain::View;
use blaze_report::terminal::{self, Color, Config, Terminal};
use bstd::Cx;
use bstd::clock::{Clock, Instant};
use bstd::env::Env;
use bstd::out::{Out, OutError};
use bstd::safety::truncate_utf8;
use crossterm::style::Stylize;
use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};

#[derive(Debug)]
pub enum RunLineError {
    Out(OutError),
    Terminal(std::io::ErrorKind),
}

impl fmt::Display for RunLineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Out(error) => write!(f, "blaze: writing progress to stderr: {error}"),
            Self::Terminal(kind) => write!(f, "blaze: rendering progress on terminal: {kind}"),
        }
    }
}

impl std::error::Error for RunLineError {}

#[derive(Clone, Copy, Debug)]
pub struct LineOpts {
    pub live: bool,
    pub terminal: Terminal,
    pub command: Command,
    pub view: View,
}

impl LineOpts {
    pub fn from_env(
        env: Option<&Env>,
        err: &Out,
        color: Choice,
        command: Command,
        view: View,
        status_every: bool,
    ) -> Result<Self, EnvError> {
        let refused = std::cell::RefCell::new(None);
        let var = |name: &str| -> Option<String> {
            if refused.borrow().is_some() {
                return None;
            }
            match env_var(env, name) {
                Ok(value) => value.map(String::from),
                Err(error) => {
                    *refused.borrow_mut() = Some(error);
                    None
                }
            }
        };
        let line = Self::new(&var, err, color, command, view, status_every);
        match refused.into_inner() {
            Some(error) => Err(error),
            None => Ok(line),
        }
    }

    pub fn new(
        var: &dyn Fn(&str) -> Option<String>,
        err: &Out,
        color: Choice,
        command: Command,
        view: View,
        status_every: bool,
    ) -> Self {
        let tty = err.is_terminal();
        let plain_ui = var("BLAZE_UI").is_some_and(|v| v == "plain");
        let live = tty
            && matches!(view, View::Person)
            && !status_every
            && !var("TERM").is_some_and(|v| v == "dumb")
            && !blaze_report::terminal::in_ci(var("CI").as_deref(), var("TF_BUILD").as_deref())
            && !plain_ui;
        let cols = if tty {
            err.size().map_or_else(
                || crossterm::terminal::size().map_or(80, |(cols, _)| cols),
                |size| size.cols,
            )
        } else {
            80
        };
        let config = Config {
            color: match color {
                Choice::Auto => Color::Auto,
                Choice::Always => Color::Always,
                Choice::Never => Color::Never,
            },
            ..Config::DEFAULT
        };
        Self {
            live,
            terminal: if tty && !plain_ui {
                terminal::detect(&config, var, true, Some(cols))
            } else {
                Terminal::PIPE
            },
            command,
            view,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct StatusOpts {
    _remote: bool,
    pub enabled: bool,
    pub terminal: Terminal,
}

impl StatusOpts {
    pub const OFF: Self = Self { _remote: false, enabled: false, terminal: Terminal::PIPE };
    pub const REMOTE: Self = Self { _remote: true, ..Self::OFF };

    pub fn for_run(command: Command, view: View, quiet: bool, terminal: Terminal) -> Self {
        Self {
            _remote: false,
            enabled: command == Command::Run && matches!(view, View::Person) && !quiet,
            terminal,
        }
    }
}

struct LaunchInfo {
    package: String,
    command: String,
}

fn escaped_text(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_control() {
            for one in ch.escape_default() {
                escaped.push(one);
            }
        } else {
            escaped.push(ch);
        }
    }
    escaped
}

fn progress_label(text: &str) -> String {
    let mut label = String::new();
    for ch in text.chars().filter(|ch| !ch.is_control()) {
        if label.len() + ch.len_utf8() > 192 {
            break;
        }
        label.push(ch);
    }
    label
}

fn command_line(bin: &str, args: &[&str]) -> String {
    let mut line = escaped_text(bin);
    for arg in args {
        line.push(' ');
        if arg.is_empty() || arg.bytes().any(|b| b.is_ascii_whitespace() || b == b'`' || b == b'"')
        {
            line.push('"');
            for ch in arg.chars() {
                if ch == '"' || ch == '\\' {
                    line.push('\\');
                }
                line.push(ch);
            }
            line.push('"');
        } else {
            line.push_str(&escaped_text(arg));
        }
    }
    line
}

fn elapsed_secs(ms: u64) -> String {
    let secs = (ms % 60_000) / 1000;
    let hundredths = (ms % 1000) / 10;
    if ms < 60_000 {
        format!("{secs}.{hundredths:02}s")
    } else {
        format!("{}m {secs:02}.{hundredths:02}s", ms / 60_000)
    }
}

fn status_line(verb: &str, detail: &str, terminal: Terminal) -> String {
    let mut line = String::new();
    for _ in 0..12usize.saturating_sub(verb.len()) {
        line.push(' ');
    }
    if terminal.depth() == blaze_report::palette::Depth::None {
        line.push_str(verb);
    } else {
        let styled = verb.green().bold();
        let _ = write!(line, "{styled}");
    }
    line.push(' ');
    line.push_str(&escaped_text(detail));
    line.push('\n');
    line
}

#[derive(Default)]
struct State {
    core: RunStatus,
    launch: Option<LaunchInfo>,
    failed: Option<RunLineError>,
    last_plain_ms: u64,
}

struct StatusRenderer<'a> {
    cx: &'a Cx,
    err: &'a Out,
    clock: &'a Clock,
    began: Instant,
    opts: StatusOpts,
    indicator: Option<Indicators>,
    telemetry: Option<std::sync::Arc<BuildTelemetry>>,
    plain_build: bool,
    every_ms: u64,
    state: Mutex<State>,
}

struct Indicators {
    multi: MultiProgress,
    bars: Mutex<BTreeMap<String, ProgressBar>>,
    stopped: AtomicBool,
}

impl Indicators {
    fn new() -> Self {
        let multi = MultiProgress::with_draw_target(ProgressDrawTarget::stderr_with_hz(8));
        Self { multi, bars: Mutex::new(BTreeMap::new()), stopped: AtomicBool::new(false) }
    }

    fn bar(&self, key: &str, done: u32, total: u32, detail: &str) {
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        let key = progress_label(key);
        let detail = progress_label(detail);
        let mut bars = self.bars.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let bar = bars.entry(key.clone()).or_insert_with(|| {
            let bar = if total > 0 {
                ProgressBar::new(u64::from(total))
            } else {
                ProgressBar::new_spinner()
            };
            let style = if total > 0 {
                ProgressStyle::with_template(
                    "{spinner:.green} {msg} {wide_bar:.cyan/blue} {pos}/{len}",
                )
            } else {
                ProgressStyle::with_template("{spinner:.green} {msg}")
            };
            if let Ok(style) = style {
                bar.set_style(style);
            }
            self.multi.add(bar)
        });
        if total > 0 {
            if bar.length().is_none() {
                if let Ok(style) = ProgressStyle::with_template(
                    "{spinner:.green} {msg} {wide_bar:.cyan/blue} {pos}/{len}",
                ) {
                    bar.set_style(style);
                }
            }
            bar.set_length(u64::from(total));
            bar.set_position(u64::from(done.min(total)));
        } else {
            bar.tick();
        }
        bar.set_message(if detail.is_empty() { key } else { format!("{key}: {detail}") });
    }

    fn snapshot(&self, snap: &DashboardSnapshot) {
        for phase in snap.phases() {
            if !matches!(phase.state, blaze_cli_core::status::PhaseState::Pending) {
                self.bar(phase.name.as_str(), phase.done, phase.total, "");
            }
        }
        let mut seen = std::collections::BTreeSet::new();
        for worker in snap.workers() {
            let key = progress_label(&format!("worker: {}", worker.label));
            seen.insert(key.clone());
            self.bar(&key, 0, 0, worker.crate_name.as_str());
        }
        self.prune("worker: ", &seen);
        self.prune("active: ", &std::collections::BTreeSet::new());
    }

    fn prune(&self, prefix: &str, seen: &std::collections::BTreeSet<String>) {
        let mut bars = self.bars.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        bars.retain(|key, bar| {
            if key.starts_with(prefix) && !seen.contains(key) {
                bar.finish_and_clear();
                self.multi.remove(bar);
                false
            } else {
                true
            }
        });
    }

    fn clear(&self) {
        let mut bars = self.bars.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, bar) in std::mem::take(&mut *bars) {
            bar.finish_and_clear();
            self.multi.remove(&bar);
        }
    }
}

impl Watch for Indicators {
    fn see(&self, step: Step<'_>) {
        match step {
            Step::Started => {
                self.stopped.store(true, Ordering::Release);
                self.clear();
            }
            Step::Says | Step::Answers => self.clear(),
            Step::Began(stage) => self.bar(stage.word(), 0, 0, ""),
            Step::Progress { stage, done, total, detail } => {
                self.bar(stage, done, total, detail.unwrap_or(""));
            }
            Step::Dashboard(snapshot) => self.snapshot(snapshot),
            Step::Activity(activity) => {
                let (done, total) = activity.progress.unwrap_or((0, 0));
                self.bar(activity.verb, done, total, activity.hint.unwrap_or(""));
                let mut seen = std::collections::BTreeSet::new();
                for group in activity.groups {
                    for item in group.items {
                        let label = progress_label(item.label);
                        let key = progress_label(&format!(
                            "active: {}: {label}",
                            group.kind.label(activity.verb),
                        ));
                        seen.insert(key.clone());
                        self.bar(&key, 0, 0, "");
                    }
                }
                self.prune("active: ", &seen);
                self.prune("worker: ", &std::collections::BTreeSet::new());
            }
            Step::Target(_)
            | Step::Placed { .. }
            | Step::Resolving { .. }
            | Step::Answered(_)
            | Step::Waits
            | Step::ProgressCap(_)
            | Step::Workers(_) => {}
        }
    }

    fn paths(&self) -> bool {
        true
    }
}

impl StatusRenderer<'_> {
    fn now_ms(&self) -> u64 {
        let elapsed = self.clock.now().since(self.began).unwrap_or(Duration::ZERO);
        u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
    }

    fn write(&self, state: &mut State, text: &str) {
        if state.failed.is_some() {
            return;
        }
        if let Err(error) =
            self.err.write_all(self.cx, text.as_bytes()).and_then(|()| self.err.flush(self.cx))
        {
            state.failed = Some(RunLineError::Out(error));
        }
    }

    fn checking(&self, target: &str) {
        if !self.opts.enabled {
            return;
        }
        if let Some(indicator) = &self.indicator {
            indicator.clear();
        }
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let text = status_line("Checking", truncate_utf8(target, 512), self.opts.terminal);
        self.write(&mut state, &text);
    }

    fn started(&self, state: &mut State) {
        if !self.opts.enabled {
            return;
        }
        let Some(launch) = state.launch.take() else {
            return;
        };
        let duration = elapsed_secs(self.now_ms());
        let finished = if launch.package.is_empty() {
            format!("in {duration}")
        } else {
            format!("{} in {duration}", launch.package)
        };
        let text = format!(
            "{}{}",
            status_line("Finished", &finished, self.opts.terminal),
            status_line("Running", &format!("`{}`", launch.command), self.opts.terminal),
        );
        self.write(state, &text);
    }

    fn finish(&self) -> Result<(), RunLineError> {
        if let Some(indicator) = &self.indicator {
            indicator.clear();
        }
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.failed.take().map_or(Ok(()), Err)
    }
}

fn update_telemetry(telemetry: &BuildTelemetry, step: Step<'_>) {
    match step {
        Step::Began(stage) => {
            let name = stage.word();
            telemetry.set_active(BuildPhase::from_stage_word(name), 1, name);
        }
        Step::Progress { stage, done, total, .. } => {
            telemetry.set_progress(u64::from(done), u64::from(total));
            telemetry.set_active(BuildPhase::from_stage_word(stage), 1, stage);
        }
        Step::Activity(activity) => {
            if let Some((done, total)) = activity.progress {
                telemetry.set_progress(u64::from(done), u64::from(total));
            }
            let span = activity
                .groups
                .first()
                .and_then(|group| group.items.first())
                .map_or(activity.verb, |item| item.label);
            telemetry.set_active(
                BuildPhase::from_stage_word(activity.verb),
                activity.active.max(1),
                span,
            );
        }
        Step::Dashboard(snapshot) => {
            if snapshot.total > 0 {
                telemetry.set_progress(u64::from(snapshot.done), u64::from(snapshot.total));
            }
            telemetry.set_active(
                BuildPhase::from_stage_word(snapshot.verb),
                u32::from(snapshot.active_workers).max(1),
                snapshot.top_root_cause().unwrap_or(snapshot.verb),
            );
        }
        Step::Says | Step::Started => telemetry.set_active(BuildPhase::Idle, 0, ""),
        Step::Target(_)
        | Step::Placed { .. }
        | Step::Resolving { .. }
        | Step::Answered(_)
        | Step::Waits
        | Step::Answers
        | Step::ProgressCap(_)
        | Step::Workers(_) => {}
    }
}

struct Background<'a> {
    indicator: Option<&'a Indicators>,
    telemetry: Option<&'a BuildTelemetry>,
}

impl Watch for Background<'_> {
    fn see(&self, step: Step<'_>) {
        if let Some(telemetry) = self.telemetry {
            update_telemetry(telemetry, step);
        }
        if let Some(indicator) = self.indicator {
            indicator.see(step);
        }
    }

    fn paths(&self) -> bool {
        self.indicator.is_some()
    }
}

impl Watch for StatusRenderer<'_> {
    fn see(&self, step: Step<'_>) {
        if let Some(telemetry) = &self.telemetry {
            update_telemetry(telemetry, step);
        }
        if let Some(indicator) = &self.indicator {
            indicator.see(step);
        }
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.core.see(step);
        match step {
            Step::Started => self.started(&mut state),
            Step::Says | Step::Answers => {}
            Step::Began(stage) => {
                if let Some(indicator) = &self.indicator {
                    if let Err(error) = indicator.multi.println(format!(
                        "blaze {}: {}",
                        state.core.command().word(),
                        stage.word()
                    )) {
                        state.failed.get_or_insert(RunLineError::Terminal(error.kind()));
                    }
                } else if self.plain_build {
                    self.write(&mut state, &format!("blaze build: {}\n", stage.word()));
                }
            }
            Step::Progress { .. } => {}
            Step::Dashboard(snapshot) => {
                if self.indicator.is_none()
                    && self.plain_build
                    && self.now_ms().saturating_sub(state.last_plain_ms) >= self.every_ms
                {
                    state.last_plain_ms = self.now_ms();
                    let (done, total) = state.core.progress();
                    let stage = state.core.stage().unwrap_or(snapshot.verb);
                    self.write(&mut state, &format!("blaze build: {stage} {done}/{total}\n"));
                }
            }
            Step::Activity(_) => {}
            Step::Target(_)
            | Step::Placed { .. }
            | Step::Resolving { .. }
            | Step::Answered(_)
            | Step::Waits
            | Step::ProgressCap(_)
            | Step::Workers(_) => {}
        }
    }

    fn paths(&self) -> bool {
        self.indicator.is_some()
    }
}

enum StatusTarget<'l, 'a> {
    Off,
    Renderer(&'l StatusRenderer<'a>),
}

pub struct RunStatusOut<'l, 'a> {
    target: StatusTarget<'l, 'a>,
}

impl RunStatusOut<'_, '_> {
    pub const NONE: RunStatusOut<'static, 'static> = RunStatusOut { target: StatusTarget::Off };

    pub fn remote_phase(&self, label: &str, active: bool) {
        if let StatusTarget::Renderer(renderer) = self.target {
            if let Some(indicator) = &renderer.indicator {
                if active {
                    let key = progress_label(&format!("remote: {}", progress_label(label)));
                    indicator.prune("remote: ", &std::collections::BTreeSet::from([key.clone()]));
                    indicator.bar(&key, 0, 0, "");
                } else {
                    indicator.prune("remote: ", &std::collections::BTreeSet::new());
                }
            }
        }
    }

    pub fn checking(&self, target: &str) {
        if let StatusTarget::Renderer(renderer) = self.target {
            renderer.checking(target);
        }
    }

    pub fn set_launch(&self, package: &str, bin: &str, args: &[&str]) {
        if let StatusTarget::Renderer(renderer) = self.target {
            if renderer.opts.enabled {
                let mut state =
                    renderer.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                state.launch = Some(LaunchInfo {
                    package: truncate_utf8(package, 128).to_string(),
                    command: truncate_utf8(&command_line(bin, args), 1024).to_string(),
                });
            }
        }
    }
}

pub fn watched_build<R>(
    cx: &Cx,
    err: &Out,
    clock: &Clock,
    opts: LineOpts,
    every: Option<Duration>,
    quiet: bool,
    work: impl FnOnce(&dyn Watch, &(dyn Watch + Sync)) -> R,
) -> Result<R, RunLineError> {
    let telemetry = std::sync::Arc::new(BuildTelemetry::new(clock.clone()));
    let _guard = ActiveTelemetryGuard::install(std::sync::Arc::clone(&telemetry));
    if quiet || !matches!(opts.view, View::Person) {
        return Ok(work(&Unwatched, &Unwatched));
    }
    let every_ms = u64::try_from(every.unwrap_or(Duration::from_secs(2)).as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    let renderer = StatusRenderer {
        cx,
        err,
        clock,
        began: clock.now(),
        opts: StatusOpts::OFF,
        indicator: (opts.live && !cx.is_simulated()).then(Indicators::new),
        telemetry: Some(std::sync::Arc::clone(&telemetry)),
        plain_build: !opts.live,
        every_ms,
        state: Mutex::new(State {
            core: RunStatus::new(RunStatusOpts { command: opts.command }),
            ..State::default()
        }),
    };
    let background = Background {
        indicator: renderer.indicator.as_ref(),
        telemetry: renderer.telemetry.as_deref(),
    };
    let result = work(&renderer, &background);
    let _ = telemetry.finish_snapshot();
    renderer.finish().map(|()| result)
}

pub fn watched<R>(
    cx: &Cx,
    err: &Out,
    clock: &Clock,
    opts: LineOpts,
    work: impl FnOnce(&dyn Watch, &(dyn Watch + Sync)) -> R,
) -> Result<R, RunLineError> {
    watched_run(cx, err, clock, opts, StatusOpts::OFF, |watch, bg, _| work(watch, bg))
}

pub fn watched_run<R>(
    cx: &Cx,
    err: &Out,
    clock: &Clock,
    opts: LineOpts,
    status: StatusOpts,
    work: impl FnOnce(&dyn Watch, &(dyn Watch + Sync), &RunStatusOut<'_, '_>) -> R,
) -> Result<R, RunLineError> {
    if !opts.live && !status.enabled {
        return Ok(work(&Unwatched, &Unwatched, &RunStatusOut::NONE));
    }
    let renderer = StatusRenderer {
        cx,
        err,
        clock,
        began: clock.now(),
        opts: status,
        indicator: (opts.live && !cx.is_simulated()).then(Indicators::new),
        telemetry: None,
        plain_build: false,
        every_ms: 0,
        state: Mutex::new(State {
            core: RunStatus::new(RunStatusOpts { command: opts.command }),
            ..State::default()
        }),
    };
    let status_out = RunStatusOut { target: StatusTarget::Renderer(&renderer) };
    let background = Background { indicator: renderer.indicator.as_ref(), telemetry: None };
    let result = work(&renderer, &background, &status_out);
    renderer.finish().map(|()| result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc_plan::CapturePair;
    use blaze_cli_core::status::{ActiveGroupRef, ActiveItemRef, Activity, Stage, WorkKind};

    fn hidden_indicators() -> Indicators {
        Indicators {
            multi: MultiProgress::with_draw_target(ProgressDrawTarget::hidden()),
            bars: Mutex::new(BTreeMap::new()),
            stopped: AtomicBool::new(false),
        }
    }

    #[test]
    fn explicit_color_never_adds_escapes_to_piped_status() {
        let streams = CapturePair::new(blaze_own::testing::heap());
        let opts = LineOpts::new(
            &|_| None::<String>,
            &streams.err,
            Choice::Always,
            Command::Run,
            View::Person,
            false,
        );
        assert!(!opts.live);
        assert_eq!(opts.terminal.depth(), blaze_report::palette::Depth::None);
        let text = status_line("Running", "café", opts.terminal);
        assert_eq!(text, "     Running café\n");
    }

    #[test]
    fn a_pipe_status_line_is_plain_and_keeps_unicode() {
        let line = status_line("Checking", "café", Terminal::PIPE);
        assert_eq!(line, "    Checking café\n");
        assert!(!line.contains('\u{1b}'));
    }

    #[test]
    fn terminal_progress_labels_cannot_inject_control_codes() {
        let label = progress_label("\u{1b}[31mfirst\nsecond");
        assert_eq!(label, "[31mfirstsecond");
        assert!(progress_label(&"é".repeat(200)).len() <= 192);
    }

    #[test]
    fn program_output_cannot_restart_indicators() {
        let indicators = hidden_indicators();
        indicators.see(Step::Began(Stage::Checking));
        assert_eq!(
            indicators.bars.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len(),
            1
        );
        indicators.see(Step::Started);
        indicators.see(Step::Began(Stage::Linking));
        assert!(
            indicators.bars.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_empty()
        );
    }

    #[test]
    fn replaced_active_items_do_not_accumulate_progress_bars() {
        let indicators = hidden_indicators();
        let first = [ActiveItemRef { label: "first", elapsed_ms: 0 }];
        let second = [ActiveItemRef { label: "second", elapsed_ms: 0 }];
        for items in [&first[..], &second[..]] {
            let groups = [ActiveGroupRef { kind: WorkKind::Blaze, items, extra: 0 }];
            indicators.see(Step::Activity(Activity {
                verb: "building",
                progress: None,
                active: 1,
                hint: None,
                groups: &groups,
            }));
        }
        let bars = indicators.bars.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(bars.len(), 2);
        assert!(!bars.contains_key("active: building: first"));
    }
}
