use super::*;
use agentbench_core::nodes::{Node, NodeLinkMade};
use agentbench_core::PressureState;

const SHOWN_SESSIONS: usize = 4;
const REFRESH: Duration = Duration::from_secs(3);

pub(super) struct NodeLink {
    pub name: String,
    pub asked: bool,
    pub made: Option<NodeLinkMade>,
}

fn gb(bytes: u64) -> String {
    let g = bytes as f64 / (1u64 << 30) as f64;
    if g >= 10.0 { format!("{g:.0} GB") } else { format!("{g:.1} GB") }
}

pub(super) fn node_look(n: &Node) -> (egui::Color32, &'static str) {
    if n.revoked {
        (FAULT, "revoked")
    } else if n.lost {
        (FAULT, "node lost")
    } else if !n.online {
        (LEGEND, "offline")
    } else if n.drained {
        (WARN, "drained")
    } else {
        match n.state {
            PressureState::Ok => (OK, "ok"),
            PressureState::Pressure => (WARN, "pressure"),
            PressureState::Critical => (FAULT, "critical"),
            PressureState::Unknown => (LEGEND, "unknown"),
        }
    }
}

fn meter_row(ui: &mut Ui, who: &str, label: &str, fraction: Option<(f32, egui::Color32)>, value: &str) {
    let tall = if agent_ui::key::phone(ui.ctx()) { 18.0 } else { 16.0 };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), tall), Sense::hover());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, format!("{who} {label} {value}")));
    let p = ui.painter();
    let label_w = 64.0;
    let value_w = 124.0;
    p.text(
        egui::pos2(rect.left(), rect.center().y),
        egui::Align2::LEFT_CENTER,
        label.to_uppercase(),
        legend_font(10.0),
        LEGEND,
    );
    p.text(
        egui::pos2(rect.right(), rect.center().y),
        egui::Align2::RIGHT_CENTER,
        value,
        figure(11.0),
        TRACE,
    );
    if let Some((f, tint)) = fraction {
        let bar_rect = egui::Rect::from_min_max(
            egui::pos2(rect.left() + label_w, rect.center().y - 3.0),
            egui::pos2((rect.right() - value_w).max(rect.left() + label_w + 20.0), rect.center().y + 3.0),
        );
        bar(p, bar_rect, f, tint);
    }
}

impl App {
    pub(super) fn nodes_supported(&self) -> bool {
        self.overview.is_some()
            && self
                .client
                .as_ref()
                .is_some_and(|h| h.server_has(h.focus().unwrap_or(0), agentbench_core::API_NODE_CONTROL))
    }

    pub(super) fn ask_nodes(&mut self) {
        if !self.nodes_supported() {
            return;
        }
        if self.nodes_asked.is_some_and(|t| t.elapsed() < REFRESH) {
            return;
        }
        self.nodes_asked = Some(Instant::now());
        if let Some(c) = &mut self.client {
            c.nodes();
        }
    }

    pub(super) fn ask_nodes_for_badges(&mut self) {
        let placed = self.overview.as_ref().is_some_and(|o| {
            o.sessions.iter().any(|s| !s.node.is_empty()) || o.worktrees.iter().any(|w| !w.node_name.is_empty())
        });
        if placed {
            self.ask_nodes();
        }
    }

    pub(super) fn ask_memory(&mut self) {
        let supported = self.overview.is_some()
            && self
                .client
                .as_ref()
                .is_some_and(|h| h.server_has(h.focus().unwrap_or(0), agentbench_core::API_WORKER_CAP));
        if !supported || self.memory_asked.is_some_and(|t| t.elapsed() < Duration::from_secs(10)) {
            return;
        }
        self.memory_asked = Some(Instant::now());
        if let Some(c) = &mut self.client {
            c.caps();
        }
    }

    pub fn set_memory(&mut self, rows: Vec<agentbench_core::SessionMemory>) {
        self.memory = rows;
    }

    pub fn memory_note(&self, session: SessionId) -> String {
        let key = agentbench_core::SessionMemory::key(session);
        self.memory.iter().find(|m| m.session == key).and_then(|m| m.note()).unwrap_or_default()
    }

    pub fn open_nodes(&mut self) {
        self.tab = Tab::Nodes;
    }

    pub fn set_tab_chat(&mut self) {
        self.tab = Tab::Chat;
    }

    pub fn nodes_shown(&self) -> usize {
        self.nodes.as_ref().map_or(0, |n| n.len())
    }

    pub(super) fn node_lost(&self, name: &str) -> bool {
        !name.is_empty() && self.nodes.iter().flatten().any(|n| n.name == name && (n.lost || n.revoked))
    }

    pub(super) fn node_word(&self, name: &str) -> String {
        if name.is_empty() {
            String::new()
        } else if self.node_lost(name) {
            format!("on {name}, node lost")
        } else {
            format!("on {name}")
        }
    }

    pub(super) fn node_reply(&mut self, list: Vec<Node>) {
        self.nodes = Some(list);
    }

    pub(super) fn node_drained(&mut self, node: Node) {
        if let Some(list) = &mut self.nodes
            && let Some(n) = list.iter_mut().find(|n| n.id == node.id)
        {
            n.drained = node.drained;
            if node.drained {
                n.reason = node.reason.clone();
            }
        }
        self.nodes_asked = None;
    }

    pub(super) fn node_link_reply(&mut self, made: NodeLinkMade) {
        if let Some(l) = &mut self.node_link {
            l.made = Some(made);
        }
    }

    pub(super) fn nodes_tab(&mut self, ui: &mut Ui) {
        if !self.nodes_supported() {
            note(ui, "This server does not manage nodes.", LEGEND);
            return;
        }
        self.ask_nodes();
        ui.ctx().request_repaint_after(REFRESH);
        let nodes = self.nodes.clone();
        let sessions: Vec<Session> = self.overview.iter().flat_map(|o| o.sessions.clone()).collect();
        let phone = ui.available_width() < 560.0;
        let mut pair = false;
        let mut drain: Option<Id> = None;
        let mut forget: Option<(Id, String)> = None;
        let can_forget = self.client.as_ref().is_some_and(|h| h.server_has(h.focus().unwrap_or(0), agentbench_core::API_NODE_FORGET));
        let mut open: Option<(SessionId, Id)> = None;
        ui.horizontal(|ui| {
            let count = nodes.as_ref().map_or(0, |n| n.len());
            Line::new().legend("nodes").measured(count.to_string()).gap(8.0).show(ui);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let key = ui.add(Key::new("pair a node").solid(READOUT));
                key.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "pair a node"));
                pair = key.clicked();
            });
        });
        ui.add_space(4.0);
        egui::ScrollArea::vertical().id_salt("nodes").auto_shrink([false, false]).show(ui, |ui| {
            ui.set_max_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;
            let Some(nodes) = &nodes else {
                note(ui, "reading nodes", LEGEND);
                return;
            };
            if nodes.is_empty() {
                note(ui, "No nodes yet. Pair one to run sessions on another machine.", LEGEND);
            }
            let cols = if phone { 1 } else { ((ui.available_width() / 380.0) as usize).clamp(1, 3) };
            let gap = 8.0;
            let width = (ui.available_width() - gap * (cols as f32 - 1.0)) / cols as f32;
            for chunk in nodes.chunks(cols) {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for n in chunk {
                        ui.allocate_ui_with_layout(Vec2::new(width, 0.0), Layout::top_down(Align::Min), |ui| {
                            ui.set_width(width);
                            let mine: Vec<&Session> = sessions.iter().filter(|s| s.node == n.name).collect();
                            node_card(ui, n, &mine, &mut drain, &mut forget, can_forget, &mut open);
                        });
                    }
                });
            }
        });
        if pair {
            self.node_link = Some(NodeLink { name: String::new(), asked: false, made: None });
        }
        if let Some(id) = drain
            && let Some(c) = &mut self.client
        {
            c.drain_node(id);
        }
        if let Some((id, name)) = forget {
            self.confirm = Some(Confirm::Node(id, name));
        }
        if let Some((sid, pid)) = open {
            self.tab = Tab::Chat;
            self.open_session(sid, pid);
        }
    }

    pub(super) fn node_link_modal(&mut self, ctx: &egui::Context) {
        let Some(mut l) = self.node_link.take() else {
            return;
        };
        let (mut close, mut make) = (false, false);
        let mut copy = false;
        let m = egui::Modal::new(egui::Id::unique("node-link"))
            .backdrop_color(egui::Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(modal_width(ctx, 500.0));
                modal_title(ui, "Pair a node");
                section(ui, "pairing link", "paste it on the new machine", |ui| {
                    row(ui, "name", |ui| {
                        field(ui, &mut l.name, "build-2");
                    });
                    match &l.made {
                        Some(made) => {
                            let mut job = egui::text::LayoutJob::simple(
                                made.link.clone(),
                                mono(11.0),
                                TRACE,
                                ui.available_width(),
                            );
                            job.wrap.break_anywhere = true;
                            let r = ui.add(egui::Label::new(job));
                            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, "pairing link"));
                            hint(ui, "Run agentbench-server worker with this link. It works once.");
                        }
                        None if l.asked => note(ui, "making the link", LEGEND),
                        None => hint(ui, "The name is optional."),
                    }
                });
                footer(ui, |ui| {
                    if l.made.is_some() {
                        if ui.add(Key::new("copy link").solid(READOUT).min_width(100.0)).clicked() {
                            copy = true;
                        }
                    } else if ui.add(Key::new("make link").solid(READOUT).min_width(100.0)).clicked() {
                        make = true;
                    }
                    if ui.add(Key::new("close").outline(VALUE).min_width(100.0)).clicked() {
                        close = true;
                    }
                });
            });
        if m.should_close() {
            close = true;
        }
        if copy && let Some(made) = &l.made {
            ctx.copy_text(made.link.clone());
        }
        if make {
            l.asked = true;
            let name = l.name.trim().to_string();
            if let Some(c) = &mut self.client {
                c.node_link((!name.is_empty()).then_some(name));
            }
        }
        if !close {
            self.node_link = Some(l);
        }
    }
}

fn node_card(
    ui: &mut Ui,
    n: &Node,
    sessions: &[&Session],
    drain: &mut Option<Id>,
    forget: &mut Option<(Id, String)>,
    can_forget: bool,
    open: &mut Option<(SessionId, Id)>,
) {
    let (tint, word) = node_look(n);
    card(
        ui,
        Some(tint),
        |ui| {
            Line::new().value(&n.name).size(12.5).elided(ui);
            chip(ui, word, tint, true).widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Label, true, format!("{} {word}", n.name))
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let can = !n.drained && !n.revoked;
                let key = ui.add(Key::new("drain").outline(FAULT).enabled(can));
                key.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, can, format!("drain {}", n.name)));
                if key.clicked() {
                    *drain = Some(n.id);
                }
                if can_forget && (n.revoked || !n.online) {
                    let gone = ui.add(Key::new("forget").outline(FAULT));
                    gone.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("forget {}", n.name)));
                    if gone.clicked() {
                        *forget = Some((n.id, n.name.clone()));
                    }
                }
            });
        },
        |ui| {
            let about = [n.os.as_str(), n.arch.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" ");
            let about = if n.version.is_empty() { about } else { format!("{about}, agentbench {}", n.version) };
            let host: Vec<&str> = n.caps.iter().map(String::as_str).filter(|c| agentbench_core::nodes::host_cap(c)).collect();
            let about = if n.online && !n.lost {
                let caps = if host.is_empty() { "caps none reported, an older build".to_string() } else { format!("caps {}", host.join(", ")) };
                format!("{about}. {caps}")
            } else {
                about
            };
            let about = n.caps_missing.iter().fold(about, |a, m| format!("{a}. lacks {m}"));
            let r = Line::new().note(&about).size(10.5).elided(ui);
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, format!("{} about {about}", n.name)));
            r.on_hover_text(&about);
            if !n.reason.is_empty() {
                let tint = if n.lost || n.revoked { FAULT } else if n.state == PressureState::Ok { LEGEND } else { WARN };
                let r = ui.add(egui::Label::new(Line::new().note(&n.reason).size(11.0).tint(tint).job()).wrap());
                r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, format!("{} reason {}", n.name, n.reason)));
            }
            ui.add_space(2.0);
            let who = n.name.as_str();
            let r = n.readings.as_ref().filter(|_| n.online && !n.lost);
            if let Some(r) = r {
                if let Some(m) = r.mem_available {
                    meter_row(ui, who, "ram free", None, &gb(m));
                }
                if let (Some(used), Some(total)) = (r.swap_used, r.swap_total)
                    && total > 0
                {
                    let f = used as f32 / total as f32;
                    let t = if f > 0.5 { WARN } else { TRACE };
                    meter_row(ui, who, "swap", Some((f, t)), &format!("{} / {}", gb(used), gb(total)));
                }
                if n.disk_free > 0 {
                    meter_row(ui, who, "disk free", None, &gb(n.disk_free));
                }
                if let Some(l) = r.load_per_core {
                    let t = if l > 1.0 { WARN } else { TRACE };
                    meter_row(ui, who, "load", Some((l / 2.0, t)), &format!("{l:.1} / core"));
                }
            } else if n.disk_free > 0 {
                meter_row(ui, who, "disk free", None, &gb(n.disk_free));
            }
            if n.online && !n.lost {
                for d in &n.disks {
                    meter_row(ui, who, &format!("{} free", d.label), None, &format!("{} / {}", gb(d.free), gb(d.total)));
                }
            }
            if n.online && !n.lost && n.cap > 0 {
                meter_row(ui, who, "workers", Some((n.running as f32 / n.cap as f32, TRACE)), &format!("{} of {}", n.running, n.cap));
            }
            if n.last_placed {
                meter_row(ui, who, "placed", None, "last placed");
            }
            if !n.gpus.is_empty() {
                meter_row(ui, who, "gpu", None, &n.gpus.join(", "));
            }
            ui.add_space(2.0);
            Line::new().legend("sessions").measured(sessions.len().to_string()).gap(8.0).size(10.0).show(ui);
            for s in sessions.iter().take(SHOWN_SESSIONS) {
                let (dot, _) = if n.lost { (FAULT, String::new()) } else { session_look(s) };
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 20.0), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("node session {}", s.title)));
                if resp.hovered() {
                    ui.painter().rect_filled(rect, 2.0, LEGEND.gamma_multiply(0.08));
                }
                ui.painter().circle_filled(egui::pos2(rect.left() + 6.0, rect.center().y), 3.5, dot);
                let mut inner = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(egui::Rect::from_min_max(egui::pos2(rect.left() + 16.0, rect.top()), rect.right_bottom()))
                        .layout(Layout::left_to_right(Align::Center)),
                );
                Line::new().value(&s.title).size(11.0).elided(&mut inner);
                if resp.clicked() {
                    *open = Some((s.id, s.project_id));
                }
            }
            if sessions.len() > SHOWN_SESSIONS {
                hint(ui, &format!("{} more", sessions.len() - SHOWN_SESSIONS));
            }
        },
    );
}
