use super::app::{App, Overlay, Pending, Pick, Tone, commands, session_rows};
use super::text::{Piece, cols, hard_wrap, line, markdown, truncate, wrap};
use agentbench_core::{ChatFilter, Entry, Id, Message, Session, SessionStatus, Usage, view};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const OUTPUT_LINES: usize = 14;
const COMPOSER_MAX: usize = 8;
const ACCENT: Color = Color::Cyan;
const DIM: Color = Color::DarkGray;

pub fn bar_cells(level: f32, cells: usize) -> String {
    let on = ((level.clamp(0.0, 1.0) * cells as f32).round() as usize).min(cells);
    format!("{}{}", "▇".repeat(on), "▁".repeat(cells - on))
}

fn state_color(state: agentbench_core::PressureState) -> Color {
    match state {
        agentbench_core::PressureState::Critical => Color::Red,
        agentbench_core::PressureState::Pressure => Color::Yellow,
        _ => ACCENT,
    }
}

pub fn work_row(app: &App, width: usize) -> Option<Line<'static>> {
    let w = app.work.as_ref()?;
    let issue = app.session.as_ref()?.issue_id?;
    if w.issue_id != issue || !w.times.phases.recorded() {
        return None;
    }
    let text = agentbench_core::work::phase_line(&w.times.phases);
    Some(line(piece(&truncate(&text, width), dim())))
}

pub fn pressure_rows(app: &App, width: usize) -> Vec<Line<'static>> {
    let slots = app.slots.as_ref().map(|s| line(piece(&truncate(s, width), dim())));
    let mut rows = pressure_bars_rows(app, width);
    if let Some(s) = slots {
        rows.insert(0, s);
    }
    rows
}

fn pressure_bars_rows(app: &App, width: usize) -> Vec<Line<'static>> {
    let Some(p) = app.pressure.as_ref().filter(|p| !p.areas.is_empty()) else { return Vec::new() };
    let names: usize = p.areas.iter().map(|a| cols(&a.area.short().to_lowercase()) + 1).sum();
    let gaps = p.areas.len().saturating_sub(1) * 2;
    let room = width.saturating_sub(names + gaps);
    let cells = (room / p.areas.len().max(1)).clamp(0, 4);
    let mut spans: Vec<Piece> = Vec::new();
    for (i, a) in p.areas.iter().enumerate() {
        if i > 0 {
            spans.push(("  ".into(), Style::default()));
        }
        spans.push((format!("{} ", a.area.short().to_lowercase()), dim()));
        spans.push((bar_cells(a.level, cells), Style::default().fg(state_color(a.state))));
    }
    let mut rows = vec![line(spans)];
    let worst = p
        .areas
        .iter()
        .filter(|a| a.state != agentbench_core::PressureState::Ok && !a.top.is_empty())
        .max_by(|a, b| a.level.total_cmp(&b.level));
    if let Some(a) = worst {
        let text = format!("{}: {}", a.area.as_str(), a.top[0].long_label());
        let text = format!("{text} {}", a.top[0].value_text);
        rows.push(line(piece(&truncate(&text, width), Style::default().fg(state_color(a.state)))));
    }
    rows
}

fn pressure_overlay(app: &App, width: usize) -> Vec<Line<'static>> {
    let mut rows = vec![line(piece("host pressure, top contributors", Style::default().add_modifier(Modifier::BOLD)))];
    let Some(p) = &app.pressure else { return rows };
    rows.push(line(piece("pressure lines, up down pick, left right change, r reset", dim())));
    let now = |name: &str| {
        p.measures.iter().find(|m| m.measure == name).and_then(|m| m.ten).map_or("no reading".to_string(), |v| format!("{v:.0} now"))
    };
    let entries = [
        format!("disk {}, line {:.0}", now("disk"), p.lines.disk),
        format!("cpu {}, line {:.0}", now("cpu"), p.lines.cpu),
        format!("ram {}, line {:.0}", now("ram"), p.lines.ram),
        format!("hold {} s", p.lines.hold_secs),
    ];
    for (i, text) in entries.iter().enumerate() {
        let on = i == app.line_at;
        let style = if on { Style::default().fg(ACCENT) } else { Style::default() };
        rows.push(line(piece(&truncate(&format!("{} {text}", if on { ">" } else { " " }), width), style)));
    }
    for a in &p.areas {
        let head = format!("{} {:.0}% {}", a.area.as_str(), a.level * 100.0, a.of);
        rows.push(line(piece(&truncate(head.trim(), width), Style::default().fg(state_color(a.state)))));
        for t in &a.top {
            let text = format!("  {:.0}% {} {}", t.share * 100.0, t.long_label(), t.value_text);
            rows.push(line(piece(&truncate(&text, width), dim())));
        }
    }
    rows
}

#[derive(Default)]
pub struct View {
    width: usize,
    expanded: bool,
    lines: Vec<Line<'static>>,
    top: u16,
    height: usize,
    start: usize,
    pad: usize,
    anchor: Option<(usize, usize)>,
    head: Option<(usize, usize)>,
    dragging: bool,
}

fn line_text(l: &Line<'_>) -> String {
    l.spans.iter().map(|s| s.content.as_ref()).collect()
}

fn slice_cols(text: &str, from: usize, to: usize) -> String {
    let mut out = String::new();
    let mut at = 0;
    for c in text.chars() {
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if at + w > from && at < to {
            out.push(c);
        }
        at += w;
    }
    out
}

impl View {
    pub fn clear_selection(&mut self) {
        self.anchor = None;
        self.head = None;
        self.dragging = false;
    }

    fn position(&self, row: u16, col: u16) -> Option<(usize, usize)> {
        let r = row.checked_sub(self.top)? as usize;
        if r >= self.height {
            return None;
        }
        let line = (self.start + r).checked_sub(self.pad)?;
        (line < self.lines.len()).then_some((line, col as usize))
    }

    fn ordered(&self) -> Option<((usize, usize), (usize, usize))> {
        let (a, h) = (self.anchor?, self.head?);
        Some(if a <= h { (a, h) } else { (h, a) })
    }

    pub fn selected_text(&self) -> Option<String> {
        let (a, h) = self.ordered()?;
        if a == h {
            return None;
        }
        let mut rows = Vec::new();
        let last = h.0.min(self.lines.len().saturating_sub(1));
        for (i, line) in self.lines.iter().enumerate().take(last + 1).skip(a.0) {
            let text = line_text(line);
            let from = if i == a.0 { a.1 } else { 0 };
            let to = if i == h.0 { h.1 + 1 } else { usize::MAX };
            rows.push(slice_cols(&text, from, to).trim_end().to_string());
        }
        Some(rows.join("\n"))
    }

    pub fn mouse(&mut self, m: crossterm::event::MouseEvent) -> Option<String> {
        use crossterm::event::{MouseButton, MouseEventKind};
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.clear_selection();
                if let Some(p) = self.position(m.row, m.column) {
                    self.anchor = Some(p);
                    self.head = Some(p);
                    self.dragging = true;
                }
                None
            }
            MouseEventKind::Drag(MouseButton::Left) if self.dragging => {
                let row = m.row.clamp(self.top, self.top + self.height.saturating_sub(1) as u16);
                if let Some(p) = self.position(row, m.column) {
                    self.head = Some(p);
                }
                None
            }
            MouseEventKind::Up(MouseButton::Left) if self.dragging => {
                self.dragging = false;
                self.selected_text()
            }
            _ => None,
        }
    }

    fn highlight(&self, buf: &mut ratatui::buffer::Buffer, body: Rect) {
        let Some((a, h)) = self.ordered() else { return };
        for r in 0..body.height as usize {
            let Some(i) = (self.start + r).checked_sub(self.pad) else { continue };
            if i < a.0 || i > h.0 {
                continue;
            }
            let from = if i == a.0 { a.1 } else { 0 };
            let to = if i == h.0 { h.1 + 1 } else { body.width as usize };
            let from = from.min(body.width as usize);
            let to = to.min(body.width as usize);
            if to > from {
                let rect = Rect::new(body.x + from as u16, body.y + r as u16, (to - from) as u16, 1);
                buf.set_style(rect, Style::default().add_modifier(Modifier::REVERSED));
            }
        }
    }
}

fn dim() -> Style {
    Style::default().fg(DIM)
}

fn piece(text: &str, style: Style) -> Vec<Piece> {
    vec![(text.to_string(), style)]
}

fn indented(text: &str, style: Style, width: usize, max: Option<usize>) -> Vec<Line<'static>> {
    let pad = piece("    ", dim());
    let mut rows: Vec<Line<'static>> = Vec::new();
    let all: Vec<&str> = text.lines().collect();
    let shown = max.map_or(all.len(), |m| m.min(all.len()));
    for l in &all[..shown] {
        rows.extend(hard_wrap(l, style, width, &pad, &pad));
    }
    if shown < all.len() {
        rows.push(line(piece(&format!("    … {} more lines", all.len() - shown), dim())));
    }
    rows
}

fn tool_lines(
    name: &str,
    input: &serde_json::Value,
    output: &Option<String>,
    error: bool,
    live: Option<&str>,
    expanded: bool,
    width: usize,
) -> Vec<Line<'static>> {
    let (mark, tint) = match (output, error) {
        (None, _) => ("◌", Color::Yellow),
        (Some(_), true) => ("✗", Color::Red),
        (Some(_), false) => ("▸", DIM),
    };
    let summary = agent_call::summary(name, input);
    let head = vec![
        (format!("{mark} "), Style::default().fg(tint)),
        (name.to_string(), Style::default().fg(tint).add_modifier(Modifier::BOLD)),
        (" ".to_string(), Style::default()),
        (truncate(&summary, width.saturating_sub(cols(name) + 4)), Style::default().fg(tint)),
    ];
    let mut rows = vec![line(head)];
    let style = if error { Style::default().fg(Color::Red) } else { dim() };
    let max = (!expanded).then_some(OUTPUT_LINES);
    let chain = agent_call::chain(name, input, output.as_deref(), error);
    if expanded {
        let call = match agent_call::shell_command(input) {
            Some(c) => (c.lines().count() > 1 || cols(c) > cols(&summary) || cols(&rows[0].to_string()) >= width).then(|| format!("$ {c}")),
            None => agent_call::body(name, input),
        };
        if let Some(call) = call {
            rows.extend(indented(call.trim_end(), Style::default(), width, None));
        }
    }
    let report = chain.as_ref().map_or(output.as_deref(), |c| c.report);
    let tail = agent_call::command_tail(name, input, output.as_deref(), live).filter(|_| output.is_none() || !expanded);
    let replaced = tail.is_some() && chain.is_none();
    if let Some(out) = report.filter(|o| (expanded || error) && !replaced && !o.trim().is_empty()) {
        let out = if agent_call::runs_commands(name) { agent_call::plain(out) } else { out.into() };
        rows.extend(indented(out.trim_end(), style, width, max));
    }
    if replaced && let Some(t) = &tail {
        rows.extend(tail_rows(t, style, width));
    }
    if let Some(c) = chain {
        rows.extend(indented(&format!("$ {}", c.command), Style::default(), width, None));
        rows.extend(indented(&c.status_line(), style, width, None));
        if let Some(t) = &tail {
            rows.extend(tail_rows(t, style, width));
        }
        if let Some(out) = c.output.filter(|_| expanded) {
            let out = agent_call::plain(out);
            let skip = max.map_or(0, |m| out.lines().count().saturating_sub(m));
            if skip > 0 {
                rows.push(line(piece(&format!("    … {skip} earlier lines"), dim())));
            }
            let tail = out.lines().skip(skip).collect::<Vec<_>>().join("\n");
            rows.extend(indented(&tail, style, width, None));
        }
    }
    rows
}

fn tail_rows(tail: &agent_call::Tail, style: Style, width: usize) -> Vec<Line<'static>> {
    let room = width.saturating_sub(4).max(1);
    tail.lines
        .lines()
        .chain(tail.status.as_deref())
        .map(|text| {
            let cut = match text.chars().count() > room {
                true => format!("{}…", text.chars().take(room - 1).collect::<String>()),
                false => text.to_string(),
            };
            line(vec![(format!("    {cut}"), style)])
        })
        .collect()
}

fn approval_lines(
    approval: &agentbench_core::Approval,
    decision: Option<&agentbench_core::ApprovalDecision>,
    width: usize,
) -> Vec<Line<'static>> {
    let tint = match approval.risk {
        agentbench_core::Risk::Severe => Color::Red,
        agentbench_core::Risk::High => Color::Yellow,
        _ => Color::Magenta,
    };
    let lead = piece("! ", Style::default().fg(tint).add_modifier(Modifier::BOLD));
    let mut rows = wrap(
        &piece(&approval.title, Style::default().add_modifier(Modifier::BOLD)),
        width,
        &lead,
        &piece("  ", dim()),
    );
    for f in &approval.facts {
        rows.extend(wrap(&piece(&format!("{}: {}", f.label, f.value), dim()), width, &piece("  ", dim()), &piece("    ", dim())));
    }
    if !approval.list.items.is_empty() {
        rows.push(line(piece(&format!("  {} ({})", approval.list.label, approval.list.items.len()), dim())));
        for item in approval.list.items.iter().take(8) {
            rows.extend(wrap(&piece(item, dim()), width, &piece("    ", dim()), &piece("      ", dim())));
        }
    }
    if !approval.reason.is_empty() {
        rows.extend(wrap(&piece(&format!("the agent says: {}", approval.reason), Style::default()), width, &piece("  ", dim()), &piece("    ", dim())));
    }
    match decision {
        Some(d) => {
            let why = if d.reason.is_empty() { String::new() } else { format!(": {}", d.reason) };
            rows.push(line(vec![
                ("  you chose ".into(), dim()),
                (format!("{}{why}", d.choice.label), Style::default().fg(if d.choice.kind.allows() { Color::Green } else { Color::Red })),
            ]));
        }
        None => {
            let keys: Vec<String> = approval.choices.iter().take(2).enumerate().map(|(i, c)| format!("{}: {}", if i == 0 { "y" } else { "n" }, c.label)).collect();
            rows.push(line(piece(&format!("  {}", keys.join("   ")), Style::default().fg(tint))));
        }
    }
    rows
}

fn question_lines(
    questions: &[agentbench_core::Question],
    answers: Option<&[String]>,
    width: usize,
) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    for (i, q) in questions.iter().enumerate() {
        let lead = piece("? ", Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD));
        rows.extend(wrap(&piece(&q.text, Style::default()), width, &lead, &piece("  ", dim())));
        if let Some(a) = answers.and_then(|a| a.get(i)) {
            rows.push(line(vec![
                ("  → ".into(), dim()),
                (a.clone(), Style::default().fg(Color::Green)),
            ]));
        }
    }
    rows
}

fn entry_lines(m: &Message, expanded: bool, width: usize) -> Vec<Line<'static>> {
    if m.rewound.is_some() {
        let text = format!("rewound {}", truncate(m.entry.text().lines().next().unwrap_or_default(), width.saturating_sub(12)));
        return vec![line(piece(&text, dim()))];
    }
    match &m.entry {
        Entry::User { text, attachments, from } => {
            let lead = piece("› ", Style::default().fg(ACCENT).add_modifier(Modifier::BOLD));
            let mut body = piece(text, Style::default().add_modifier(Modifier::BOLD));
            if !attachments.is_empty() {
                body.push((format!("  [{} files]", attachments.len()), dim()));
            }
            if !m.client_ids.is_empty() {
                body.push(("  (delivered)".into(), Style::default().fg(Color::Green)));
            }
            let mut rows = Vec::new();
            if !from.is_empty() {
                rows.push(line(piece(&format!("from {}", from.join(", ")), dim())));
            }
            for para in text_paragraphs(&body) {
                rows.extend(wrap(&para, width, &lead, &piece("  ", dim())));
            }
            rows
        }
        Entry::Assistant { text } => markdown(text, width),
        Entry::Thinking { text } if expanded => {
            let style = dim().add_modifier(Modifier::ITALIC);
            let mut rows = vec![line(piece("thinking", dim()))];
            rows.extend(indented(text.trim(), style, width, None));
            rows
        }
        Entry::Thinking { text } => {
            let first = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
            vec![line(vec![
                ("thinking ".into(), dim()),
                (truncate(first, width.saturating_sub(10)), dim().add_modifier(Modifier::ITALIC)),
            ])]
        }
        Entry::Tool { name, input, output, error, live, media, .. } => {
            let mut lines = tool_lines(name, input, output, *error, live.as_deref(), expanded, width);
            for m in media {
                let f = m.opens();
                let label = agent_call::media_label(&f.name, &f.mime, f.size, m.width, m.height);
                lines.push(line(vec![("  ".into(), dim()), (truncate(&label, width.saturating_sub(2)), dim())]));
            }
            lines
        }
        Entry::Question { question, answer, .. } => {
            let answers = answer.as_ref().map(|a| [a.clone()]);
            question_lines(std::slice::from_ref(question), answers.as_ref().map(|a| &a[..]), width)
        }
        Entry::Questions { questions, answers, .. } => {
            question_lines(questions, answers.as_deref(), width)
        }
        Entry::Approval { approval, decision, .. } => approval_lines(approval, decision.as_ref(), width),
        Entry::Error { text } => {
            let lead =
                piece("error ", Style::default().fg(Color::Red).add_modifier(Modifier::BOLD));
            wrap(
                &piece(text, Style::default().fg(Color::Red)),
                width,
                &lead,
                &piece("      ", dim()),
            )
        }
        Entry::Notice { text } => wrap(&piece(text, dim()), width, &[], &[]),
        Entry::Warning { text } => {
            wrap(&piece(text, Style::default().fg(Color::Yellow)), width, &[], &[])
        }
        Entry::File { text, file } => wrap(
            &piece(&format!("file: {} ({}) {text}", file.name, file.size), dim()),
            width,
            &[],
            &[],
        ),
        Entry::Diagnostics { text, .. } => tool_lines(
            "diagnostics",
            &serde_json::json!({ "message": "language server" }),
            &Some(agentbench_core::diagnostics_findings(text)),
            false,
            None,
            expanded,
            width,
        ),
        Entry::Wire { .. } | Entry::Unknown => Vec::new(),
        Entry::Summary { text } if text.is_empty() => {
            vec![line(piece("── cleared: the agent starts afresh here ──", dim()))]
        }
        Entry::Section { text, covers, topic } => {
            let mut rows = vec![line(piece(
                &format!("── folded {covers} older messages (topic: {topic}) into a summary ──"),
                dim(),
            ))];
            rows.extend(markdown(text, width));
            rows
        }
        Entry::Summary { text } => {
            let mut rows =
                vec![line(piece("── compacted: the agent carries on from this summary ──", dim()))];
            rows.extend(markdown(text, width));
            rows
        }
    }
}

fn text_paragraphs(body: &[Piece]) -> Vec<Vec<Piece>> {
    let mut paras: Vec<Vec<Piece>> = vec![Vec::new()];
    for (text, style) in body {
        let mut parts = text.split('\n');
        if let Some(first) = parts.next() {
            paras.last_mut().expect("one").push((first.to_string(), *style));
        }
        for rest in parts {
            paras.push(vec![(rest.to_string(), *style)]);
        }
    }
    paras
}

#[allow(clippy::too_many_arguments)]
pub fn transcript_marked(
    messages: &[Message],
    queued: &[String],
    pending: &[(String, String)],
    expanded: bool,
    width: usize,
    filter: ChatFilter,
    open: &std::collections::HashSet<Id>,
    hits: &[Id],
) -> (Vec<Line<'static>>, Vec<(Id, usize)>) {
    let mut rows: Vec<Line<'static>> = Vec::new();
    let mut starts: Vec<(Id, usize)> = Vec::new();
    let mut prev: Option<&Entry> = None;
    let messages = agentbench_core::shown(messages);
    let plan = view::plan(&messages, filter, open);
    for (m, p) in messages.iter().zip(&plan) {
        if let Some(run) = &p.head {
            if !rows.is_empty() {
                rows.push(Line::default());
            }
            starts.push((m.id, rows.len()));
            rows.push(line(piece(&format!("  {}", run.label()), dim())));
            prev = None;
        }
        if !p.show {
            continue;
        }
        let mut body = entry_lines(m, expanded, width);
        if body.is_empty() {
            continue;
        }
        if hits.contains(&m.id)
            && let Some(first) = body.first_mut()
        {
            first.spans.insert(0, Span::styled("\u{258c}", Style::default().fg(Color::Yellow)));
        }
        let tight = matches!(
            (prev, &m.entry),
            (Some(Entry::Tool { .. }), Entry::Tool { .. })
                | (Some(Entry::Thinking { .. }), Entry::Tool { .. })
                | (Some(Entry::Tool { .. }), Entry::Thinking { .. })
                | (Some(Entry::Thinking { .. }), Entry::Thinking { .. })
        );
        if !rows.is_empty() && !tight {
            rows.push(Line::default());
        }
        starts.push((m.id, rows.len()));
        rows.extend(body);
        prev = Some(&m.entry);
    }
    for (text, state) in pending {
        if !rows.is_empty() {
            rows.push(Line::default());
        }
        let failed = state.starts_with("failed");
        let lead = piece("› ", dim());
        let mut body = piece(text, dim());
        let tint = if failed { Style::default().fg(Color::Red) } else { dim() };
        body.push((format!("  ({state})"), tint));
        for para in text_paragraphs(&body) {
            rows.extend(wrap(&para, width, &lead, &piece("  ", dim())));
        }
    }
    for text in queued {
        if !rows.is_empty() {
            rows.push(Line::default());
        }
        let lead = piece("› ", dim());
        let mut body = piece(text, dim());
        body.push(("  (queued)".into(), dim()));
        for para in text_paragraphs(&body) {
            rows.extend(wrap(&para, width, &lead, &piece("  ", dim())));
        }
    }
    (rows, starts)
}

fn usage_text(u: &Usage) -> String {
    let mut parts = Vec::new();
    if !u.model.is_empty() {
        parts.push(u.model.clone());
    }
    if let Some(f) = u.fill() {
        parts.push(format!("{:.0}% of {}k", f * 100.0, u.window / 1000));
    }
    if u.cost_usd > 0.0 {
        parts.push(format!("${:.2}", u.cost_usd));
    }
    parts.join("  ")
}

fn spend_text(app: &App) -> String {
    let Some(report) = &app.report else { return String::new() };
    let now = crate::store::now();
    let mut parts: Vec<String> = report
        .quotas
        .iter()
        .filter(|q| !q.expired(now))
        .map(|q| q.label(now))
        .collect();
    if report.spend.total_usd > 0.0 {
        let mine = report
            .spend
            .projects
            .iter()
            .find(|p| p.project_id == app.project.id)
            .map_or(0.0, |p| p.total_usd);
        parts.push(format!(
            "${:.2} today, ${mine:.2} project",
            report.spend.today_usd
        ));
    }
    if parts.is_empty() { String::new() } else { format!("{}  ", parts.join("  ")) }
}

fn status_line(app: &App, width: usize) -> Line<'static> {
    let (tone, text) = match &app.flash {
        Some((Tone::Error, t, _)) => (Color::Red, t.clone()),
        Some((Tone::Info, t, _)) => (Color::Yellow, t.clone()),
        None => (DIM, String::new()),
    };
    if !text.is_empty() {
        return line(piece(&truncate(&text, width), Style::default().fg(tone)));
    }
    if let Some((_, quoted)) = &app.reply_to {
        return line(piece(
            &truncate(&format!("replying to: {quoted}  esc cancels"), width),
            Style::default().fg(Color::Cyan),
        ));
    }
    let mut left: Vec<Piece> = Vec::new();
    match app.session.as_ref().map(|s| s.status) {
        Some(SessionStatus::Running) => match app.session.as_ref().and_then(|s| s.paused_until) {
            Some(t) => left.push((
                format!("paused for quota until {}", agentbench_core::clock_hm(t)),
                Style::default().fg(Color::Magenta),
            )),
            None => left.push((
                format!("{} working", SPINNER[app.frame % SPINNER.len()]),
                Style::default().fg(Color::Yellow),
            )),
        },
        Some(SessionStatus::Waiting) => {
            left.push(("? waiting for your answer".to_string(), Style::default().fg(Color::Magenta)))
        }
        Some(SessionStatus::Failed) => {
            left.push(("failed".into(), Style::default().fg(Color::Red)))
        }
        Some(SessionStatus::Unavailable) => {
            left.push(("provider unavailable".into(), Style::default().fg(Color::Red)))
        }
        _ => {
            if let Some(m) = app.session.as_ref().and_then(|s| s.merging.as_ref()) {
                left.push((m.label(agentbench_core::now_ms()), Style::default().fg(Color::Yellow)));
            }
        }
    }
    if !app.online {
        left.push(("  offline".into(), Style::default().fg(Color::Red)));
    }
    let spend = spend_text(app);
    let right = match &app.session {
        Some(s) => {
            let model = s.model.clone().filter(|m| !m.is_empty()).unwrap_or_else(|| s.agent.clone());
            format!("{spend}{model}  {}", usage_text(&s.usage))
        }
        None => {
            let model = app.model.as_deref().map(|m| format!("  {m}")).unwrap_or_default();
            format!("{spend}{}{model}", app.agent)
        }
    };
    let used: usize = left.iter().map(|(t, _)| cols(t)).sum();
    let right = truncate(right.trim(), width.saturating_sub(used + 2));
    let gap = width.saturating_sub(used + cols(&right));
    left.push((" ".repeat(gap), Style::default()));
    left.push((right, dim()));
    line(left)
}

fn title_line(app: &App, width: usize) -> Line<'static> {
    let title = app.session.as_ref().map(|s| s.title.as_str()).unwrap_or("new chat");
    let from = app.base.as_deref().map(|b| format!("  from {b}")).unwrap_or_default();
    let rest = format!(" {}{}", title, from);
    let head = "agentbench";
    let mut spans = vec![
        (head.to_string(), Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
        (truncate(&rest, width.saturating_sub(cols(head))), dim()),
    ];
    spans.retain(|(t, _)| !t.is_empty());
    line(spans)
}

fn option_rows(pending: &Pending, pick: &Pick, width: usize) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    let index = pick.index.min(pending.questions.len() - 1);
    let q = &pending.questions[index];
    let head = if pending.questions.len() > 1 {
        format!("question {} of {}", index + 1, pending.questions.len())
    } else {
        "question".to_string()
    };
    rows.push(line(piece(&head, Style::default().fg(Color::Magenta))));
    for (i, o) in q.options.iter().enumerate() {
        let on = i == pick.at;
        let box_ = if q.multiple {
            if pick.checked.get(i).copied().unwrap_or(false) { "[x] " } else { "[ ] " }
        } else {
            ""
        };
        let marker = if on { "❯ " } else { "  " };
        let style = if on {
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let label = truncate(&format!("{box_}{}", o), width.saturating_sub(8));
        rows.push(line(vec![
            (marker.into(), style),
            (format!("{} ", i + 1), dim()),
            (label, style),
        ]));
    }
    let on = pick.at == q.options.len();
    let style = if on { Style::default().fg(ACCENT).add_modifier(Modifier::BOLD) } else { dim() };
    rows.push(line(vec![
        ((if on { "❯ " } else { "  " }).into(), style),
        ("o other: type your own answer".into(), style),
    ]));
    let hint = if q.multiple {
        "↑↓ move  space tick  enter send  1-9 tick"
    } else {
        "↑↓ move  enter pick  1-9 pick now"
    };
    rows.push(line(piece(hint, dim())));
    rows
}

fn menu_rows(app: &App, width: usize) -> Vec<Line<'static>> {
    let items = app.slash_menu();
    let at = app.menu_at.min(items.len().saturating_sub(1));
    items
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let on = i == at;
            let name = format!("/{} {}", c.name, c.args);
            let style = if on { Style::default().fg(ACCENT) } else { Style::default() };
            let pad = " ".repeat(28usize.saturating_sub(cols(&name)).max(1));
            let about = truncate(&c.about, width.saturating_sub(cols(&name) + pad.len() + 2));
            line(vec![
                ((if on { "❯ " } else { "  " }).into(), style),
                (name, style),
                (pad, Style::default()),
                (about, dim()),
            ])
        })
        .collect()
}

fn overlay_lines(app: &App, width: usize) -> Vec<Line<'static>> {
    match &app.overlay {
        Overlay::None => Vec::new(),
        Overlay::Pressure => pressure_overlay(app, width),
        Overlay::Help => {
            let mut rows = vec![line(piece("keys", Style::default().add_modifier(Modifier::BOLD)))];
            for (k, about) in [
                ("enter", "send"),
                ("alt+enter, ctrl+j, \\ enter", "new line"),
                ("up / down", "recall earlier messages"),
                ("esc, ctrl+c", "stop the agent"),
                ("ctrl+c twice, ctrl+d", "leave; the agent keeps working"),
                ("pgup / pgdn, wheel", "scroll"),
                ("ctrl+end", "back to the bottom"),
                ("ctrl+o", "show tool output and thinking"),
                ("ctrl+p", "top contributors to host pressure"),
                ("t (when scrolled up), ctrl+t", "cycle the view: everything, text and tools, text only"),
                ("/, ctrl+f", "search this chat; enter next, shift+tab back, esc close"),
            ] {
                rows.push(line(vec![
                    (format!("  {k:<28}"), Style::default().fg(ACCENT)),
                    (about.into(), dim()),
                ]));
            }
            rows.push(Line::default());
            rows.push(line(piece("commands", Style::default().add_modifier(Modifier::BOLD))));
            for c in commands() {
                let name = format!("/{} {}", c.name, c.args);
                rows.push(line(vec![
                    (format!("  {name:<28}"), Style::default().fg(ACCENT)),
                    (truncate(&c.about, width.saturating_sub(32)), dim()),
                ]));
            }
            rows.push(Line::default());
            rows.push(line(piece("any key to close", dim())));
            rows
        }
        Overlay::Sessions { items, at } => {
            let mut rows = vec![line(piece(
                "earlier chats  ↑↓ move  ←→ fold  enter open  esc close",
                Style::default().add_modifier(Modifier::BOLD),
            ))];
            if items.is_empty() {
                rows.push(line(piece("  none yet", dim())));
            }
            for (i, row) in session_rows(items, &app.folded_families, app.project.supervisor).iter().enumerate() {
                let s = row.item;
                let on = i == *at;
                let style = if on { Style::default().fg(ACCENT) } else { Style::default() };
                let kids = row.kids.label();
                let mark = match (row.kids.total(), row.open) {
                    (0, _) => "",
                    (_, true) => "▾ ",
                    (_, false) => "▸ ",
                };
                let lead = format!("{}{mark}", "  ".repeat(row.depth));
                let used = 18 + lead.chars().count() + if kids.is_empty() { 0 } else { kids.len() + 2 };
                rows.push(line(vec![
                    ((if on { "❯ " } else { "  " }).into(), style),
                    (lead, dim()),
                    (truncate(&s.title, width.saturating_sub(used)), style),
                    (format!("  {kids}"), Style::default().fg(Color::Yellow)),
                    (format!("  {}", s.model.clone().filter(|m| !m.is_empty()).unwrap_or_else(|| s.agent.clone())), dim()),
                    (format!("  {}", s.merging.as_ref().map_or_else(|| s.status.as_str().to_string(), |m| m.label(agentbench_core::now_ms()))), dim()),
                ]));
            }
            rows
        }
        Overlay::Reply { rows: items, at } => {
            let mut rows = vec![line(piece(
                "reply to  ↑↓ move  enter pick  esc close  (open ones marked)",
                Style::default().add_modifier(Modifier::BOLD),
            ))];
            for (i, (id, text, open)) in items.iter().enumerate() {
                let on = i == *at;
                let style = if on { Style::default().fg(ACCENT) } else { dim() };
                rows.push(line(vec![
                    ((if on { "❯ " } else { "  " }).into(), style),
                    ((if *open { "open " } else { "     " }).into(), Style::default().fg(Color::Yellow)),
                    (format!("#{id} "), dim()),
                    (truncate(text, width.saturating_sub(24)), style),
                ]));
            }
            rows
        }
        Overlay::Rewind { rows: items, at, edit } => {
            let mut rows = vec![line(piece(
                if edit.is_some() {
                    "rewind: enter replaces it and removes all after  esc cancel"
                } else {
                    "rewind to  enter edit  r remove it and all after  esc"
                },
                Style::default().add_modifier(Modifier::BOLD),
            ))];
            if items.is_empty() {
                rows.push(line(piece("  none yet", dim())));
            }
            for (i, (id, text)) in items.iter().enumerate() {
                let on = edit.is_none() && i == *at;
                let style = if on { Style::default().fg(ACCENT) } else { dim() };
                rows.push(line(vec![
                    ((if on { "❯ " } else { "  " }).into(), style),
                    (format!("#{id} "), dim()),
                    (truncate(text, width.saturating_sub(16)), style),
                ]));
            }
            rows
        }
    }
}

fn session_ready(s: &Option<Session>) -> bool {
    s.is_some()
}

pub fn draw(f: &mut Frame, app: &mut App, view: &mut View) {
    let area = f.area();
    let width = area.width as usize;
    app.editor.width = width.saturating_sub(2).max(2);

    let (composer_rows, cursor) = app.editor.layout(width.saturating_sub(2).max(2));
    let shown_from = composer_rows.len().saturating_sub(COMPOSER_MAX);
    let composer_h = (composer_rows.len() - shown_from) as u16;

    let choosing = app.choosing();
    let mut pressure = pressure_rows(app, width);
    if let Some(row) = work_row(app, width) {
        pressure.insert(0, row);
    }
    let side: Vec<Line<'static>> = if app.overlay == Overlay::Pressure {
        pressure_overlay(app, width)
    } else if app.overlay != Overlay::None {
        overlay_lines(app, width)
    } else if let Some((pending, pick)) = &choosing {
        option_rows(pending, pick, width)
    } else {
        menu_rows(app, width)
    };
    let side_h = (side.len() as u16).min(area.height.saturating_sub(composer_h + 4));

    let pressure_h = (pressure.len() as u16).min(area.height.saturating_sub(composer_h + side_h + 4));

    let [title, pressure_area, body, side_area, rule, input, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(pressure_h),
        Constraint::Min(1),
        Constraint::Length(side_h),
        Constraint::Length(1),
        Constraint::Length(composer_h),
        Constraint::Length(1),
    ])
    .areas(area);

    let title_text = match &app.find {
        Some(f) => {
            let count = if f.text.is_empty() {
                String::new()
            } else if f.matches.is_empty() {
                "  0 of 0".to_string()
            } else {
                format!("  {} of {}", f.at + 1, f.matches.len())
            };
            line(piece(
                &truncate(&format!("find: {}{count}  enter next, shift+tab back, esc close", f.text), width),
                Style::default().fg(Color::Yellow),
            ))
        }
        None => {
            let shown = match app.filter {
                ChatFilter::Everything => String::new(),
                other => format!("  [{}]", other.label()),
            };
            let mut l = title_line(app, width.saturating_sub(cols(&shown)));
            if !shown.is_empty() {
                l.spans.push(Span::styled(shown, Style::default().fg(Color::Yellow)));
            }
            l
        }
    };
    f.render_widget(Paragraph::new(title_text), title);
    if pressure_h > 0 {
        f.render_widget(Paragraph::new(pressure), pressure_area);
    }
    if app.lines_stale || view.width != width || view.expanded != app.expanded {
        let queued = app.session.as_ref().map(|s| s.queued.clone()).unwrap_or_default();
        let mut queued = queued;
        if let Some(s) = &app.session {
            app.consumed.hide(s.id, &mut queued);
        }
        let pending = app.session.as_ref().map(|s| app.outbox.labels(s.id)).unwrap_or_default();
        let (lines, starts) = transcript_marked(
            &app.messages,
            &queued,
            &pending,
            app.expanded,
            width,
            app.filter,
            &app.open_runs,
            &app.find.as_ref().map(|f| f.matches.clone()).unwrap_or_default(),
        );
        view.lines = lines;
        app.starts = starts;
        view.width = width;
        view.expanded = app.expanded;
        app.lines_stale = false;
    }
    let total = view.lines.len();
    let height = body.height as usize;
    let max_scroll = total.saturating_sub(height);
    let wanted = app.find.as_mut().filter(|f| f.go).and_then(|f| {
        f.go = false;
        f.matches.get(f.at).copied()
    });
    if let Some(id) = wanted {
        if view::reveal(&agentbench_core::shown(&app.messages), app.filter, &mut app.open_runs, id) {
            app.lines_stale = true;
            if let Some(f) = app.find.as_mut() {
                f.go = true;
            }
        } else if let Some((_, row)) = app.starts.iter().find(|(i, _)| *i == id) {
            app.scroll = total.saturating_sub(row + height / 2).min(max_scroll);
        }
    }
    app.scroll = app.scroll.min(max_scroll);
    let end = total - app.scroll;
    let start = end.saturating_sub(height);
    let mut visible: Vec<Line<'static>> = view.lines[start..end].to_vec();
    view.top = body.y;
    view.height = height;
    view.start = start;
    view.pad = 0;
    if session_ready(&app.session) || total > 0 {
        view.pad = height.saturating_sub(visible.len());
        while visible.len() < height {
            visible.insert(0, Line::default());
        }
    } else {
        visible = welcome(app, height);
        view.height = 0;
    }
    f.render_widget(Paragraph::new(visible), body);
    view.highlight(f.buffer_mut(), body);
    if app.scroll > 0 {
        let tag = format!(" ↓ {} more lines ", app.scroll);
        let w = cols(&tag) as u16;
        let r = Rect::new(
            body.right().saturating_sub(w),
            body.bottom().saturating_sub(1),
            w.min(body.width),
            1,
        );
        f.render_widget(
            Paragraph::new(Span::styled(tag, Style::default().fg(Color::Black).bg(DIM))),
            r,
        );
    }

    if side_h > 0 {
        f.render_widget(Clear, side_area);
        f.render_widget(Paragraph::new(side), side_area);
    }

    let busy = app.busy();
    let rule_style = if busy { Style::default().fg(Color::Yellow) } else { dim() };
    f.render_widget(Paragraph::new(Span::styled("─".repeat(width), rule_style)), rule);

    let hint = match &choosing {
        Some(_) => String::new(),
        None => composer_hint(app),
    };
    let rows: Vec<Line<'static>> = composer_rows[shown_from..]
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let lead = if shown_from + i == 0 { "› " } else { "  " };
            let mut spans = vec![Span::styled(lead, Style::default().fg(ACCENT))];
            if r.is_empty() && composer_rows.len() == 1 && app.editor.is_empty() {
                spans.push(Span::styled(hint.clone(), dim()));
            } else {
                spans.push(Span::raw(r.clone()));
            }
            Line::from(spans)
        })
        .collect();
    f.render_widget(Paragraph::new(rows), input);
    f.render_widget(Paragraph::new(status_line(app, width)), status);

    if choosing.is_none() && app.overlay == Overlay::None {
        let (row, col) = cursor;
        if row >= shown_from {
            let y = input.y + (row - shown_from) as u16;
            let x = (input.x + 2 + col as u16).min(input.right().saturating_sub(1));
            f.set_cursor_position((x, y));
        }
    }
}

fn composer_hint(app: &App) -> String {
    if app.pending().is_some() {
        "type your answer".into()
    } else if app.busy() {
        "steer the agent while it works".into()
    } else if app.session.is_none() {
        "say something to start a chat, / for commands".into()
    } else {
        "tell the agent what to do next".into()
    }
}

fn welcome(app: &App, height: usize) -> Vec<Line<'static>> {
    let mut rows = vec![Line::default(); height.saturating_sub(5) / 2];
    rows.push(line(piece(
        "agentbench chat",
        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
    )));
    rows.push(line(piece(&format!("talking to {} in {}", app.agent, app.project.path), dim())));
    rows.push(Line::default());
    rows.push(line(piece("/ for commands, /resume for an earlier chat, /help for keys", dim())));
    rows
}

#[cfg(test)]
mod tests {
    use super::super::app::tests::*;
    use super::*;
    use agentbench_core::Question;
    use crossterm::event::{KeyCode, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn render(app: &mut App, w: u16, h: u16) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut view = View::default();
        term.draw(|f| draw(f, app, &mut view)).unwrap();
        let buf = term.backend().buffer().clone();
        (0..h)
            .map(|y| {
                (0..w)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    fn joined(rows: &[String]) -> String {
        rows.join("\n")
    }

    #[test]
    fn a_rewound_row_is_shown_as_a_marker_line() {
        let mut m = msg(1, Entry::user("kept"));
        m.rewound = Some("head".into());
        let rows = entry_lines(&m, false, 80);
        assert_eq!(line_text(&rows[0]), "rewound kept");
        let mut a = app();
        a.open(
            session(SessionStatus::Idle),
            vec![msg(1, Entry::user("one")), msg(2, Entry::Assistant { text: "ok".into() })],
        );
        a.messages[1].rewound = Some("open".into());
        let rows = render(&mut a, 60, 12);
        assert!(joined(&rows).contains("rewound ok"), "{}", joined(&rows));
    }

    #[test]
    fn the_reply_picker_marks_open_messages_and_the_chip_names_the_target() {
        let mut a = app();
        a.open(
            session(SessionStatus::Idle),
            vec![msg(1, Entry::user("is it shipped?")), msg(2, Entry::user("thanks"))],
        );
        a.key(press(KeyCode::Char('r')), 10);
        let all = joined(&render(&mut a, 60, 12));
        assert!(all.contains("reply to") && all.contains("open") && all.contains("is it shipped?"), "{all}");
        a.key(press(KeyCode::Down), 10);
        a.key(press(KeyCode::Enter), 10);
        let all = joined(&render(&mut a, 60, 12));
        assert!(all.contains("replying to: is it shipped?"), "{all}");
        let narrow = joined(&render(&mut a, 30, 12));
        assert!(narrow.contains("replying to"), "{narrow}");
    }

    #[test]
    fn the_rewind_picker_lists_the_user_messages() {
        let mut a = app();
        a.open(
            session(SessionStatus::Idle),
            vec![
                msg(1, Entry::user("first ask")),
                msg(2, Entry::Assistant { text: "done".into() }),
                msg(3, Entry::user("second ask")),
            ],
        );
        a.slash("rewind", "", "/rewind");
        let rows = render(&mut a, 60, 14);
        let all = joined(&rows);
        assert!(all.contains("rewind to"), "{all}");
        let picker = all.split_once("rewind to").unwrap().1.to_string();
        assert!(picker.contains("second ask") && picker.contains("first ask"), "{picker}");
        assert!(picker.find("second ask") < picker.find("first ask"), "{picker}");
    }

    #[test]
    fn dragging_over_the_transcript_selects_text_to_copy() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut a = app();
        a.open(
            session(SessionStatus::Idle),
            vec![msg(1, Entry::Assistant { text: "secret-token-123 here".into() })],
        );
        let mut term = Terminal::new(TestBackend::new(50, 12)).unwrap();
        let mut view = View::default();
        term.draw(|f| draw(f, &mut a, &mut view)).unwrap();
        let buf = term.backend().buffer().clone();
        let row = (0..12u16)
            .find(|&y| (0..50u16).map(|x| buf[(x, y)].symbol()).collect::<String>().contains("secret"))
            .unwrap();
        let ev = |kind, column| MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE };
        assert_eq!(view.mouse(ev(MouseEventKind::Down(MouseButton::Left), 0)), None);
        assert_eq!(view.mouse(ev(MouseEventKind::Drag(MouseButton::Left), 16)), None);
        let got = view.mouse(ev(MouseEventKind::Up(MouseButton::Left), 16));
        assert_eq!(got.as_deref(), Some("secret-token-123"));
    }

    #[test]
    fn a_new_chat_shows_the_welcome_and_the_composer() {
        let mut a = app();
        let out = render(&mut a, 60, 14);
        assert!(joined(&out).contains("agentbench chat"));
        assert!(joined(&out).contains("say something to start a chat"));
        assert!(out[13].contains("native"));
    }

    #[test]
    fn the_transcript_shows_messages_oldest_first_at_the_bottom() {
        let mut a = app();
        a.open(
            session(SessionStatus::Idle),
            vec![
                msg(1, Entry::user("what is 2+2")),
                msg(2, Entry::Assistant { text: "It is **four**.".into() }),
            ],
        );
        let out = render(&mut a, 50, 12);
        let text = joined(&out);
        let q = text.find("› what is 2+2").expect("user line");
        let r = text.find("It is four.").expect("assistant line");
        assert!(q < r);
        assert!(!text.contains("**"));
    }

    #[test]
    fn scrolled_up_shows_older_lines_and_a_marker() {
        let mut a = app();
        let msgs =
            (1..=30).map(|i| msg(i, Entry::Assistant { text: format!("line {i}") })).collect();
        a.open(session(SessionStatus::Idle), msgs);
        let bottom = joined(&render(&mut a, 40, 12));
        assert!(bottom.contains("line 30"));
        a.scroll = 20;
        let up = joined(&render(&mut a, 40, 12));
        assert!(!up.contains("line 30"));
        assert!(up.contains("more lines"));
        a.scroll = 10_000;
        let top = joined(&render(&mut a, 40, 12));
        assert!(top.contains("line 1"));
        assert!(a.scroll < 10_000);
    }

    #[test]
    fn tool_output_is_hidden_until_expanded_but_errors_always_show() {
        let seen = agentbench_core::ToolMedia {
            file: agentbench_core::Attachment { id: 1, name: "render.png".into(), mime: "image/png".into(), size: 2048 },
            width: 600,
            height: 320,
            full: None,
        };
        let looked = Entry::Tool {
            call_id: "m".into(),
            name: "read_file".into(),
            input: serde_json::json!({"path": "/tmp/x/render.png"}),
            output: Some("seen".into()),
            error: false,
            live: None,
            media: vec![seen],
        };
        let text = entry_lines(&msg(1, looked), false, 60).iter().map(line_text).collect::<Vec<_>>().join("\n");
        assert!(text.contains("render.png  2 KB  600x320"), "{text}");
        let tool = |output: &str, error| Entry::Tool {
            call_id: "c".into(),
            name: "bash".into(),
            input: serde_json::json!({"command": "ls -la"}),
            output: Some(output.into()),
            error, live: None,
            media: Vec::new(),
        };
        let mut a = app();
        a.open(
            session(SessionStatus::Idle),
            vec![msg(1, tool("file-one", false)), msg(2, tool("no such file", true))],
        );
        let text = joined(&render(&mut a, 50, 14));
        assert!(text.contains("bash ls -la"));
        assert!(!text.contains("file-one"));
        assert!(text.contains("no such file"));
        a.expanded = true;
        assert!(joined(&render(&mut a, 50, 14)).contains("file-one"));
    }

    #[test]
    fn diagnostics_after_an_edit_show_as_a_row_that_opens_to_the_findings() {
        let note = "<language-server-diagnostics>\nChecked by the language server after your edit; this is the harness speaking, not the user. Fix what is yours:\nsrc/lib.rs: 1 error (rust)\n</language-server-diagnostics>";
        let mut a = app();
        a.open(
            session(SessionStatus::Idle),
            vec![msg(1, Entry::Diagnostics { text: note.into(), broken: vec![] })],
        );
        let text = joined(&render(&mut a, 60, 14));
        assert!(text.contains("diagnostics language server"), "{text}");
        assert!(!text.contains("src/lib.rs"));
        a.expanded = true;
        let text = joined(&render(&mut a, 60, 14));
        assert!(
            text.contains("src/lib.rs: 1 error") && !text.contains("harness speaking"),
            "{text}"
        );
    }

    #[test]
    fn every_edit_and_the_chained_command_show_in_the_terminal() {
        let input = serde_json::json!({"path": "a.rs", "edits": [{"oldText": "a", "newText": "FIRST"}, {"oldText": "b", "newText": "SECOND"}], "files": [{"path": "b.rs", "edits": [{"oldText": "c", "newText": "THIRD"}]}], "then": "make all"});
        let output = Some("edited a.rs: 2 replacements\n\n$ make all\nBUILT\n[exit 0 in 1.0s]".to_string());
        let text = |expanded| tool_lines("edit_file", &input, &output, false, None, expanded, 60).iter().map(|l| l.to_string() + "\n").collect::<String>();
        let folded = text(false);
        for want in ["3 edits in 2 files", "$ make all", "exit 0 in 1.0s, 2 lines", "BUILT"] {
            assert!(folded.contains(want), "{want}: {folded}");
        }
        let open = text(true);
        for want in ["+ FIRST", "+ SECOND", "+ THIRD", "b.rs (1 edit)", "$ make all", "BUILT", "exit 0"] {
            assert!(open.contains(want), "{want}: {open}");
        }
        let script = serde_json::json!({"command": "cd x\nmake LAST"});
        assert!(tool_lines("bash", &script, &None, false, None, true, 60).iter().any(|l| l.to_string().contains("make LAST")));
    }

    #[test]
    fn a_running_tool_is_marked_and_long_output_is_cut() {
        let long = (1..=40).map(|i| format!("row{i}")).collect::<Vec<_>>().join("\n");
        let rows =
            tool_lines("bash", &serde_json::json!({"command": "x"}), &Some(long.clone()), true, None, false, 40);
        let text: String = rows
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.to_string()).collect::<String>() + "\n")
            .collect();
        assert!(text.contains("row14"));
        assert!(!text.contains("row15"));
        assert!(text.contains("26 more lines"));
        let all = tool_lines("bash", &serde_json::json!({"command": "x"}), &Some(long), false, None, true, 40);
        assert!(all.iter().any(|l| l.to_string().contains("row40")), "expanded shows everything");
        let running =
            tool_lines("bash", &serde_json::json!({"command": "x"}), &None, false, None, false, 40);
        assert!(running[0].spans[0].content.starts_with('◌'));
    }

    #[test]
    fn a_command_shows_its_last_four_lines_while_it_runs_and_after() {
        let input = serde_json::json!({"command": "make"});
        let text = |output: Option<&str>, error, live: Option<&str>, expanded| {
            let output = output.map(str::to_string);
            tool_lines("bash", &input, &output, error, live, expanded, 40).iter().map(|l| l.to_string() + "\n").collect::<String>()
        };
        let running = text(None, false, Some("LIVE1\nLIVE2"), false);
        assert!(running.contains("    LIVE1\n    LIVE2\n"), "{running}");
        let out = format!("r1\nr2\nr3\nr4\n\x1b[31m{}\x1b[0m\n[exit 1 in 1.0s]", "w".repeat(90));
        let folded = text(Some(&out), true, None, false);
        assert!(!folded.contains("r1") && !folded.contains('\u{1b}'), "{folded}");
        assert!(folded.contains("    r2\n") && folded.contains("…\n    exit 1 in 1.0s"), "{folded}");
        let open = text(Some(&out), true, None, true);
        assert!(open.contains("r1") && !open.contains('\u{1b}'), "{open}");
    }

    #[test]
    fn a_waiting_approval_draws_its_facts_and_the_y_and_n_hints() {
        use agentbench_core::{Approval, ApprovalKind, Fact, FactList, Risk};
        let mut a = app();
        let approval = Approval {
            kind: ApprovalKind::RestartServer,
            title: "Restart the agentbench server".into(),
            reason: "a new build is installed".into(),
            facts: vec![Fact::new("Drain limit", "600 s"), Fact::new("Version now", "0.11.0")],
            list: FactList { label: "Running turns".into(), items: vec!["fix login (agentbench)".into()] },
            risk: Risk::Severe,
            choices: Approval::standard_choices(),
            ..Default::default()
        };
        a.open(session(SessionStatus::Waiting), vec![msg(1, Entry::Approval { id: "a".into(), approval: Box::new(approval), decision: None, at: 1 })]);
        let text = joined(&render(&mut a, 70, 24));
        for want in ["Restart the agentbench server", "Drain limit: 600 s", "Version now: 0.11.0", "Running turns (1)", "fix login (agentbench)", "the agent says: a new build is installed", "y: Allow once", "n: Deny"] {
            assert!(text.contains(want), "{want} missing in\n{text}");
        }
    }

    #[test]
    fn a_waiting_question_lists_its_options_with_the_cursor_row() {
        let mut a = app();
        a.open(
            session(SessionStatus::Waiting),
            vec![msg(
                1,
                Entry::Question {
                    id: "q".into(),
                    question: Question {
                        text: "pick one".into(),
                        options: vec!["red".into(), "blue".into()],
                        multiple: false,
                        secret: false,
                    },
                    answer: None,
                },
            )],
        );
        let out = render(&mut a, 50, 16);
        let text = joined(&out);
        assert!(text.contains("❯ 1 red"));
        assert!(text.contains("  2 blue"));
        assert!(text.contains("o other"));
        assert!(text.contains("waiting for your answer"));
    }

    #[test]
    fn the_slash_menu_appears_above_the_composer() {
        let mut a = app();
        type_text(&mut a, "/th");
        let text = joined(&render(&mut a, 70, 14));
        assert!(text.contains("/thinking"));
        assert!(!text.contains("/quit"));
    }

    #[test]
    fn help_and_the_chat_picker_replace_the_menu() {
        let mut a = app();
        a.overlay = Overlay::Help;
        let text = joined(&render(&mut a, 90, 40));
        assert!(text.contains("alt+enter"));
        assert!(text.contains("/resume"));
        let mut s = session(SessionStatus::Idle);
        s.title = "planning the trip".into();
        a.overlay = Overlay::Sessions { items: vec![s], at: 0 };
        assert!(joined(&render(&mut a, 90, 20)).contains("planning the trip"));
    }

    #[test]
    fn the_chat_picker_nests_a_child_and_counts_it_on_the_parent() {
        let mut a = app();
        let mut parent = session(SessionStatus::Idle);
        parent.title = "planning the trip".into();
        let mut child = session(SessionStatus::Running);
        child.id = agentbench_core::SessionId(uuid::Uuid::from_u128(7));
        child.parent = Some(parent.id);
        child.title = "book the train".into();
        a.overlay = Overlay::Sessions { items: vec![child, parent.clone()], at: 0 };
        for width in [90, 46] {
            let text = joined(&render(&mut a, width, 20));
            assert!(text.contains("❯ ▾ plan"), "{text}");
            assert!(text.contains("1 running"), "{text}");
            assert!(text.contains("    book"), "{text}");
        }
        a.folded_families.insert(parent.id);
        let text = joined(&render(&mut a, 90, 20));
        assert!(text.contains("▸ planning") && !text.contains("book the train"), "{text}");
    }

    #[test]
    fn a_long_composer_grows_then_scrolls_to_the_cursor() {
        let mut a = app();
        for i in 0..12 {
            type_text(&mut a, &format!("row {i}"));
            a.key(with(crossterm::event::KeyCode::Enter, crossterm::event::KeyModifiers::ALT), 10);
        }
        let text = joined(&render(&mut a, 40, 24));
        assert!(!text.contains("row 0"));
        assert!(text.contains("row 11"));
    }

    #[test]
    fn the_pressure_line_shows_a_block_bar_per_area_and_the_worst_culprit() {
        use agentbench_core::{AreaReading, Contributor, ContributorKind, HostPressure, PressureArea, PressureState};
        let mut a = app();
        a.open(session(SessionStatus::Idle), vec![]);
        let top = Contributor { kind: ContributorKind::Session, issue: Some(2043), title: "Basalt comparison".into(), share: 0.34, value_text: "14G".into(), ..Default::default() };
        let area = |area, level, state, top| AreaReading { area, level, state, of: "41G used".into(), top, ..Default::default() };
        a.pressure = Some(HostPressure {
            enabled: true,
            areas: vec![
                area(PressureArea::Cpu, 0.5, PressureState::Ok, vec![]),
                area(PressureArea::Memory, 1.0, PressureState::Pressure, vec![top]),
                area(PressureArea::Io, 0.0, PressureState::Ok, vec![]),
                area(PressureArea::Swap, 0.25, PressureState::Ok, vec![]),
            ],
            ..Default::default()
        });
        let out = render(&mut a, 60, 12);
        assert_eq!(out[1], "cpu ▇▇▁▁  mem ▇▇▇▇  io ▁▁▁▁  swap ▇▁▁▁", "{out:?}");
        assert_eq!(out[2], "memory: session #2043 Basalt comparison 14G");
        let narrow = render(&mut a, 30, 12);
        assert!(narrow[1].chars().count() <= 30 && narrow[1].starts_with("cpu "), "{narrow:?}");
        a.key(with(crossterm::event::KeyCode::Char('p'), crossterm::event::KeyModifiers::CONTROL), 10);
        let list = joined(&render(&mut a, 60, 14));
        assert!(list.contains("top contributors") && list.contains("34% session #2043 Basalt comparison 14G"), "{list}");
    }

    fn worked_session() -> (App, agentbench_core::work::IssueWork) {
        use agentbench_core::work::{IssueWork, Phases, ToolSplit, WorkTimes};
        let mut s = session(SessionStatus::Idle);
        s.issue_id = Some(7);
        let mut a = app();
        a.open(s, vec![msg(1, Entry::user("hi"))]);
        let phases = Phases {
            planning_ms: 6 * 60_000,
            working_ms: 61 * 60_000,
            tools: ToolSplit { build_ms: 15 * 60_000, model_ms: 22 * 60_000, edit_ms: 4 * 60_000, ..Default::default() },
            review_wait_ms: 4 * 60_000,
            provider_wait_ms: 192 * 60_000,
            ..Default::default()
        };
        let w = IssueWork { issue_id: 7, times: WorkTimes { phases, ..Default::default() }, ..Default::default() };
        (a, w)
    }

    #[test]
    fn the_phase_line_shows_under_the_title_of_an_issue_session() {
        let (mut a, w) = worked_session();
        a.work = Some(w);
        let rows = render(&mut a, 120, 14);
        let text = joined(&rows);
        assert!(
            text.contains("planning 6m, working 1h 1m (build and test 15m, model 22m, edits 4m), review 4m, provider wait 3h 12m"),
            "{text}"
        );
        let narrow = render(&mut a, 40, 14);
        assert!(narrow.iter().all(|r| cols(r) <= 40), "{narrow:?}");
    }

    #[test]
    fn the_title_line_names_the_base_when_one_is_recorded() {
        let (mut a, _) = worked_session();
        assert!(!joined(&render(&mut a, 100, 14)).contains("from main"));
        a.base = Some("main @ abc12345".into());
        let text = joined(&render(&mut a, 100, 14));
        assert!(text.contains("from main @ abc12345"), "{text}");
        let narrow = render(&mut a, 30, 14);
        assert!(narrow.iter().all(|r| cols(r) <= 30), "{narrow:?}");
    }

    #[test]
    fn no_phase_line_for_another_issue_or_before_anything_is_recorded() {
        let (mut a, mut w) = worked_session();
        w.issue_id = 8;
        a.work = Some(w);
        assert!(!joined(&render(&mut a, 120, 14)).contains("planning"));
        let (mut a, mut w) = worked_session();
        w.times.phases = Default::default();
        a.work = Some(w);
        assert!(!joined(&render(&mut a, 120, 14)).contains("planning"));
    }

    #[test]
    fn the_slots_line_shows_one_row_per_host_and_truncates_to_the_width() {
        let mut a = app();
        a.open(session(SessionStatus::Idle), vec![]);
        a.slots = Some("9 of 10 slots: primary 4 (1 held back: memory 6 GB over its line (pressure_ram_pct 80)), i9 5".into());
        let wide = joined(&render(&mut a, 120, 14));
        assert!(wide.contains("9 of 10 slots: primary 4 (1 held back: memory 6 GB over its line (pressure_ram_pct 80)), i9 5"), "{wide}");
        let narrow = render(&mut a, 30, 14);
        assert!(narrow.iter().all(|r| r.chars().count() <= 30), "{narrow:?}");
        assert!(joined(&narrow).contains("9 of 10 slots"), "{narrow:?}");
    }

    #[test]
    fn the_pressure_overlay_lists_the_lines_and_arrows_change_them() {
        use agentbench_core::{HostPressure, MeasureReading, PressureLines};
        use crate::tui::app::Cmd;
        use crossterm::event::{KeyCode, KeyModifiers};
        let mut a = app();
        a.open(session(SessionStatus::Idle), vec![]);
        a.pressure = Some(HostPressure {
            enabled: true,
            lines: PressureLines { disk: 80.0, cpu: 80.0, ram: 80.0, hold_secs: 60, settings: Default::default() },
            measures: vec![MeasureReading { measure: "disk".into(), ten: Some(49.0), sixty: Some(40.0), line: 80.0, note: String::new() }],
            ..Default::default()
        });
        a.key(with(KeyCode::Char('p'), KeyModifiers::CONTROL), 10);
        let list = joined(&render(&mut a, 60, 16));
        assert!(list.contains("> disk 49 now, line 80"), "{list}");
        assert!(list.contains("  cpu no reading, line 80") && list.contains("hold 60 s"), "{list}");
        let cmd = a.key(with(KeyCode::Right, KeyModifiers::NONE), 10);
        let Some(Cmd::PressureLines(p)) = cmd else { panic!("arrow sends a patch") };
        assert_eq!(p.pressure_disk_pct, Some(81.0));
        a.key(with(KeyCode::Down, KeyModifiers::NONE), 10);
        a.key(with(KeyCode::Down, KeyModifiers::NONE), 10);
        a.key(with(KeyCode::Down, KeyModifiers::NONE), 10);
        let Some(Cmd::PressureLines(p)) = a.key(with(KeyCode::Char('r'), KeyModifiers::NONE), 10) else { panic!("reset sends a patch") };
        assert_eq!(p.pressure_hold_secs, Some(60));
        let narrow = render(&mut a, 30, 16);
        assert!(narrow.iter().all(|r| r.chars().count() <= 30), "{narrow:?}");
    }

    #[test]
    fn the_status_line_shows_the_quota_and_spend() {
        let mut a = app();
        let now = crate::store::now();
        a.report = Some(agentbench_core::UsageReport {
            spend: agentbench_core::Spend {
                today_usd: 1.25,
                total_usd: 1.25,
                projects: vec![agentbench_core::ProjectSpend {
                    project_id: a.project.id,
                    today_usd: 1.25,
                    total_usd: 1.25,
                }],
            },
            quotas: vec![agentbench_core::Quota {
                host: "h".into(),
                window: "5h".into(),
                used_pct: 78.0,
                resets_at: now + 7_800_000,
                updated_at: now,
                ..Default::default()
            }],
        });
        a.open(session(SessionStatus::Idle), vec![]);
        let out = render(&mut a, 100, 10);
        let last = out.last().unwrap();
        assert!(last.contains("5h 78%, resets "), "{last}");
        assert!(last.contains("$1.25 today, $1.25 project"), "{last}");
        let mut paused = session(SessionStatus::Running);
        paused.paused_until = Some(now + 7_800_000);
        a.open(paused, vec![]);
        let last = render(&mut a, 100, 10).last().unwrap().clone();
        assert!(last.contains("paused for quota until"), "{last}");
        assert!(!last.contains("waiting for your answer"), "{last}");
    }

    #[test]
    fn the_status_line_shows_progress_the_model_and_cost() {
        let mut a = app();
        let mut s = session(SessionStatus::Running);
        s.usage.model = "qwen".into();
        s.usage.context = 5_000;
        s.usage.window = 20_000;
        s.usage.cost_usd = 0.5;
        a.open(s, vec![]);
        let out = render(&mut a, 70, 10);
        let last = out.last().unwrap();
        assert!(last.contains("working"), "{last}");
        assert!(last.contains("qwen  25% of 20k  $0.50"), "{last}");
    }

    #[test]
    fn rendering_never_panics_on_tiny_terminals() {
        let mut a = app();
        a.open(
            session(SessionStatus::Waiting),
            vec![msg(
                1,
                Entry::Question {
                    id: "q".into(),
                    question: Question {
                        text: "x".into(),
                        options: vec!["a".into(); 20],
                        multiple: true,
                        secret: false,
                    },
                    answer: None,
                },
            )],
        );
        type_text(&mut a, "hello");
        for (w, h) in [(1, 1), (5, 3), (10, 6), (20, 4)] {
            render(&mut a, w, h);
        }
    }

    fn long_chat() -> App {
        let mut a = app();
        let tool = |id, name: &str| msg(id, Entry::Tool { call_id: format!("c{id}"), name: name.into(), input: serde_json::json!({}), output: Some("out".into()), error: false, live: None, media: Vec::new() });
        let mut rows = Vec::new();
        for i in 0..20 {
            let base = i * 10 + 1;
            rows.push(msg(base, Entry::user(format!("question {i}"))));
            rows.push(msg(base + 1, Entry::Thinking { text: "pondering".into() }));
            rows.push(tool(base + 2, "bash"));
            rows.push(tool(base + 3, if i == 12 { "zebra_tool" } else { "read" }));
            rows.push(msg(base + 4, Entry::Assistant { text: format!("answer {i}") }));
        }
        a.open(session(SessionStatus::Idle), rows);
        a
    }

    #[test]
    fn the_text_only_view_folds_tool_runs_into_a_count_line() {
        let mut a = long_chat();
        a.filter = ChatFilter::TextOnly;
        let shown = joined(&render(&mut a, 70, 30));
        assert!(shown.contains("2 tool calls hidden"), "{shown}");
        assert!(!shown.contains("pondering") && !shown.contains("bash"), "{shown}");
        assert!(shown.contains("answer 19"), "{shown}");
        assert!(shown.contains("[text only]"), "{shown}");
    }

    #[test]
    fn t_cycles_the_view_when_scrolled_up() {
        let mut a = long_chat();
        render(&mut a, 70, 12);
        a.scroll_by(5);
        a.key(press(KeyCode::Char('t')), 10);
        assert_eq!(a.filter, ChatFilter::TextAndTools);
        a.key(press(KeyCode::Char('t')), 10);
        assert_eq!(a.filter, ChatFilter::TextOnly);
        a.key(press(KeyCode::Char('t')), 10);
        assert_eq!(a.filter, ChatFilter::Everything);
        assert_eq!(a.editor.text(), "");
    }

    #[test]
    fn slash_search_finds_steps_and_opens_a_hidden_run() {
        let mut a = long_chat();
        a.filter = ChatFilter::TextOnly;
        render(&mut a, 70, 12);
        a.scroll_by(5);
        a.key(press(KeyCode::Char('/')), 10);
        for c in "zebra".chars() {
            a.key(press(KeyCode::Char(c)), 10);
        }
        assert_eq!(a.find.as_ref().unwrap().matches.len(), 1);
        let rows = render(&mut a, 70, 12);
        assert!(joined(&rows).contains("find: zebra  1 of 1"), "{}", joined(&rows));
        let rows = render(&mut a, 70, 12);
        assert!(joined(&rows).contains("zebra_tool"), "the hidden run opened: {}", joined(&rows));
        a.key(press(KeyCode::Esc), 10);
        assert!(a.find.is_none());
        a.key(press(KeyCode::Char('/')), 10);
        for c in "answer 1".chars() {
            a.key(press(KeyCode::Char(c)), 10);
        }
        let total = a.find.as_ref().unwrap().matches.len();
        assert_eq!(total, 11);
        a.key(press(KeyCode::Enter), 10);
        assert_eq!(a.find.as_ref().unwrap().at, 1);
        a.key(with(KeyCode::BackTab, KeyModifiers::SHIFT), 10);
        assert_eq!(a.find.as_ref().unwrap().at, 0);
    }

    #[test]
    fn a_sent_message_the_server_never_sent_turns_failed_and_slash_discard_is_offered() {
        let mut a = app();
        let s = session(SessionStatus::Idle);
        let sid = s.id;
        a.open(s, vec![msg(1, Entry::user("go"))]);
        let body = a.outbox.queue(sid, "squash lumina", Vec::new(), false, None, 1);
        let id = body.client_id.clone().unwrap();
        a.reply(crate::tui::app::Reply::Sent(id.clone(), Default::default()));
        let mut row = msg(2, Entry::Notice { text: "not sent, the turn ended first: squash lumina".into() });
        row.client_ids = vec![id];
        a.reply(crate::tui::app::Reply::Refreshed(session(SessionStatus::Idle), vec![row]));
        a.lines_stale = true;
        let shown = joined(&render(&mut a, 90, 12));
        assert!(shown.contains("(failed: not sent, the turn ended first)"), "{shown}");
        assert_eq!(a.slash("discard", "", "/discard"), Some(Some(crate::tui::app::Cmd::Discard)));
        assert_eq!(a.discard_pending().len(), 1);
        let shown = joined(&render(&mut a, 90, 12));
        assert!(!shown.contains("(failed"), "{shown}");
        assert!(a.outbox.is_empty());
    }

    #[test]
    fn each_send_state_shows_in_the_transcript() {
        let mut a = app();
        let s = session(SessionStatus::Idle);
        let sid = s.id;
        a.open(s, vec![msg(1, Entry::user("go"))]);
        let body = a.outbox.queue(sid, "squash lumina", Vec::new(), false, None, 1);
        let id = body.client_id.clone().unwrap();
        a.lines_stale = true;
        let shown = joined(&render(&mut a, 60, 12));
        assert!(shown.contains("squash lumina  (sending)"), "{shown}");
        a.reply(crate::tui::app::Reply::SendFailed(id.clone(), "no route".into(), true));
        a.lines_stale = true;
        let shown = joined(&render(&mut a, 60, 12));
        assert!(shown.contains("(waiting for network)"), "{shown}");
        a.reply(crate::tui::app::Reply::SendFailed(id.clone(), "the server said no".into(), false));
        a.lines_stale = true;
        let shown = joined(&render(&mut a, 80, 12));
        assert!(shown.contains("(failed: the server said no)"), "{shown}");
        a.outbox.retry(&id);
        a.reply(crate::tui::app::Reply::Sent(id.clone(), Default::default()));
        a.lines_stale = true;
        let shown = joined(&render(&mut a, 60, 12));
        assert!(shown.contains("(sent)"), "{shown}");
        let mut row = msg(2, Entry::user("squash lumina"));
        row.client_ids = vec![id];
        a.reply(crate::tui::app::Reply::Refreshed(session(SessionStatus::Idle), vec![row]));
        let shown = joined(&render(&mut a, 60, 12));
        assert!(!shown.contains("(sent)"), "delivered leaves the pending list: {shown}");
        assert!(shown.contains("squash lumina  (delivered)"), "{shown}");
        assert!(!shown.contains('✓'), "the TUI marks delivery in words, not glyphs: {shown}");
    }

    #[test]
    fn queued_messages_are_listed_after_the_transcript() {
        let mut a = app();
        let mut s = session(SessionStatus::Running);
        s.queued = vec!["steer".into()];
        a.open(s, vec![msg(1, Entry::user("go"))]);
        let shown = joined(&render(&mut a, 40, 10));
        assert!(shown.contains("steer  (queued)"), "{shown}");
        assert!(shown.find("go").unwrap() < shown.find("steer").unwrap());
    }

    #[test]
    fn a_queued_line_is_hidden_once_its_stored_row_arrives_while_the_overview_still_lists_it() {
        let mut a = app();
        let mut running = session(SessionStatus::Running);
        running.queued = vec!["squash lumina".into()];
        a.open(running.clone(), vec![msg(1, Entry::user("go"))]);
        a.reply(crate::tui::app::Reply::Refreshed(
            running.clone(),
            vec![msg(2, Entry::user("squash lumina"))],
        ));
        let shown = joined(&render(&mut a, 40, 12));
        assert!(!shown.contains("(queued)"), "{shown}");
        assert_eq!(shown.matches("squash lumina").count(), 1, "{shown}");
        running.queued = Vec::new();
        a.reply(crate::tui::app::Reply::Refreshed(running.clone(), Vec::new()));
        running.queued = vec!["squash lumina".into()];
        a.reply(crate::tui::app::Reply::Refreshed(running, Vec::new()));
        let shown = joined(&render(&mut a, 40, 12));
        assert!(
            shown.contains("squash lumina  (queued)"),
            "a new send of the same words queues again: {shown}"
        );
    }
}
