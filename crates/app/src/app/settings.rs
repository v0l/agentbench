//! The settings dialog and its tabs: server and pairing, speech, appearance.

use super::*;
use agentbench_core::{Automation, Risky};

impl App {
    pub(super) fn open_settings(&mut self) {
        let (url, token, pin) = self
            .client
            .as_ref()
            .filter(|_| self.remote)
            .map(|c| (c.server.url.clone(), c.server.token.clone(), c.server.pin.clone()))
            .unwrap_or_default();
        let asking_agent = self.client.is_some() && !cfg!(target_os = "android");
        self.settings = Some(Settings {
            page: Page::General,
            project_filter: String::new(),
            renaming: None,
            deploying: None,
            speech: self.speech.clone(),
            place: if self.remote || self.local.is_none() { Where::Remote } else { Where::Local },
            url,
            token,
            pin,
            servers: self.servers.clone(),
            server_name: self.server_name.clone(),
            server_status: self.server_statuses(),
            retrust: HashMap::new(),
            external: self.external.clone(),
            thinking: self.thinking,
            alerts: self.alerts,
            alerts_managed: self.alerts_managed,
            issues_first: self.issues_first,
            frame_stats: self.frame_stats,
            scan: false,
            pair_token: self.client.as_ref().map(|c| c.server.token.clone()).unwrap_or_default(),
            pair_url: self.client.as_ref().map(|c| c.server.url.clone()).unwrap_or_default(),
            face: self.face.clone(),
            agent_error: None,
            asking_agent,
            model: agentbench_core::ModelSettings {
                url: String::new(),
                model: String::new(),
                key: String::new(),
                has_key: false,
                steps: 0,
                compact_at: agentbench_core::DEFAULT_COMPACT_AT,
                fold_idle_secs: agentbench_core::DEFAULT_FOLD_IDLE_SECS,
                fold_at: agentbench_core::DEFAULT_FOLD_AT,
                fold_keep: agentbench_core::DEFAULT_FOLD_KEEP,
                low: Default::default(),
                medium: Default::default(),
                high: Default::default(),
                effort: String::new(),
                max_tokens: 0,
            },
            loaded: false,
            models: None,
            asking: false,
            title: agentbench_core::TitleSettings {
                enabled: true,
                url: String::new(),
                model: String::new(),
                key: String::new(),
                has_key: false,
            },
            title_loaded: false,
            title_models: None,
            title_asking: false,
            supervisor_model: String::new(),
            supervisor_loaded: false,
            restart: None,
            shell: None,
            restart_asked: false,
            web_search: None,
            web_test: None,
            web_testing: false,
            audio: None,
            voices: None,
            speech_models: None,
        });
        if let Some(c) = &mut self.client {
            c.audio_status();
            c.voices();
            c.speech_models();
        }
        // The agent's settings are not shown on a phone, so they are not asked for.
        if !cfg!(target_os = "android")
            && let Some(c) = &mut self.client
        {
            c.supervisor_model();
            c.model();
        }
        if !cfg!(target_os = "android")
            && self.client.as_ref().is_some_and(|h| h.server_has(h.focus().unwrap_or(0), agentbench_core::API_SHELL_SETTING))
            && let Some(c) = &mut self.client
        {
            c.shell_settings();
        }
        if !cfg!(target_os = "android")
            && self.client.as_ref().is_some_and(|h| h.server_has(h.focus().unwrap_or(0), agentbench_core::API_RESTART))
            && let Some(c) = &mut self.client
        {
            c.restart_settings();
        }
        if !cfg!(target_os = "android")
            && self.client.as_ref().is_some_and(|h| h.server_has(h.focus().unwrap_or(0), agentbench_core::API_WEB_SEARCH))
            && let Some(c) = &mut self.client
        {
            c.web_search();
        }
    }

    /// Whether the server fields in the dialog name a different server from the one in use.
    pub(super) fn server_changed(&self, st: &Settings) -> bool {
        match st.place {
            Where::Local => self.remote || (self.client.is_none() && self.starting.is_none()),
            Where::Remote => {
                !self.remote
                    || self.client.as_ref().is_none_or(|c| {
                        c.server.url.trim() != st.url.trim()
                            || c.server.token.trim() != st.token.trim()
                            || c.server.pin.trim() != st.pin.trim()
                    })
            }
        }
    }

    pub(super) fn settings_modal(&mut self, ctx: &egui::Context) {
        let Some(mut st) = self.settings.take() else {
            return;
        };
        let (mut save, mut close, mut probe, mut probe_title) = (false, false, false, false);
        let mut restart_now = false;
        let mut web_test = false;
        let mut clip_action = None;
        let recording = self.voice.recording();
        let local_voice = self.local_voice(&st.speech);
        let mut providers = false;
        let can_close = self.client.is_some() || self.starting.is_some();
        let has_local = self.local.is_some();
        let installed = self.installed.clone();
        let scanning = self.font_scan.is_some();
        let main_list = self.agent_models.get("native").cloned();
        let lost_nodes = self.lost_node_names();
        let project_rows: Vec<(agentbench_core::Project, Vec<Worktree>)> = self
            .overview
            .iter()
            .flat_map(|o| &o.projects)
            .filter(|p| !p.builtin())
            .map(|p| {
                let trees = self.overview.iter().flat_map(|o| &o.worktrees);
                (p.clone(), trees.filter(|w| w.project_id == p.id).cloned().collect())
            })
            .collect();
        let mut project_action: Option<ProjectAction> = None;
        let default_level = self.default_level();
        let judge_default = self
            .autopilot()
            .filter(|_| self.client.as_ref().is_some_and(|h| h.server_has(h.focus().unwrap_or(0), agentbench_core::API_JUDGE_GOALS)))
            .map(|a| a.judge_unset_goals);
        let server_work = self.client.as_ref().is_some_and(|h| h.server_has(h.focus().unwrap_or(0), agentbench_core::API_ISSUE_WORK));
        let m = egui::Modal::new(egui::Id::unique("settings"))
            .backdrop_color(egui::Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(modal_width(ctx, 540.0));
                modal_title(ui, "Settings");
                // The agent and the chat titles are set up on the server's own machine; a phone
                // only needs to know where the server is and how it should look and sound.
                let pages = if cfg!(target_os = "android") {
                    vec![(Page::General, "general"), (Page::Speech, "voice")]
                } else {
                    vec![
                        (Page::General, "general"),
                        (Page::Speech, "speech"),
                        (Page::Projects, "projects"),
                        (Page::Agent, "agent"),
                        (Page::Titles, "titles"),
                    ]
                };
                tabs(ui, &mut st.page, &pages);
                // One height for every page, so the dialog does not jump as you move between them.
                let body_h = (ctx.content_rect().height() - 260.0).clamp(240.0, 520.0);
                egui::ScrollArea::vertical()
                    .min_scrolled_height(body_h)
                    .max_height(body_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                ui.set_width(ui.available_width() - 12.0);
                if st.page == Page::General {
                    if !cfg!(target_os = "android") && can_close {
                        section(ui, "providers", "how agentbench reaches a model", |ui| {
                            note(ui, "Sign in with a Claude or ChatGPT subscription, add an API key or point at your own server, and pick the models chats start on.", LEGEND);
                            let key = ui.add(Key::new("set up providers").solid(READOUT));
                            key.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "set up providers"));
                            if key.clicked() {
                                providers = true;
                            }
                            if st.supervisor_loaded {
                                let about = "The model level or name the supervisor chat runs on when a provider does not set one. Empty uses high.";
                                if ui.ctx().content_rect().width() < 720.0 {
                                    ui.add(egui::Label::new(egui_bench::text::legend("supervisor")).wrap());
                                    field(ui, &mut st.supervisor_model, "high");
                                    hint(ui, about);
                                } else {
                                    row_help(ui, "supervisor", about, |ui| {
                                        field(ui, &mut st.supervisor_model, "high");
                                    });
                                }
                            }
                        });
                        ui.add_space(14.0);
                    }
                    server_section(ui, &mut st, has_local);
                    ui.add_space(14.0);
                    servers_section(ui, &mut st);
                    ui.add_space(14.0);
                    // A phone is what scans the code, so it has no use for showing one.
                    if !cfg!(target_os = "android") {
                        pair_section(ui, &mut st);
                        ui.add_space(14.0);
                    }
                    appearance_section(ui, &mut st.face, &installed, scanning);
                    ui.add_space(14.0);
                    section(ui, "chats", "kept on this device", |ui| {
                        if crate::notify::available() {
                            row_help(
                                ui,
                                "alerts",
                                "Tell me when an agent needs an answer, a chat fails or an agent finishes, even with the app closed. Keeps a quiet notification up while watching.",
                                |ui| {
                                    if tap_toggle(ui, if st.alerts { "on" } else { "off" }, st.alerts).clicked() {
                                        st.alerts = !st.alerts;
                                    }
                                },
                            );
                            if st.alerts {
                                row_help(
                                    ui,
                                    "handled chats",
                                    "Alert for chats the supervisor or autopilot handles. Off keeps the phone quiet for them, since they judge, answer or send them back.",
                                    |ui| {
                                        if tap_toggle(ui, if st.alerts_managed { "on" } else { "off" }, st.alerts_managed).clicked() {
                                            st.alerts_managed = !st.alerts_managed;
                                        }
                                    },
                                );
                            }
                        }
                        row_help(ui, "show thinking", "Show the model's reasoning in the transcript.", |ui| {
                            if tap_toggle(ui, if st.thinking { "on" } else { "off" }, st.thinking).clicked() {
                                st.thinking = !st.thinking;
                            }
                        });
                        toggle_row(
                            ui,
                            "show frame stats",
                            "Draw fps, frame time and texture uploads in the top corner, for finding what makes scrolling slow.",
                            &mut st.frame_stats,
                        );
                    });
                    if let Some(r) = st.restart.as_mut() {
                        ui.add_space(14.0);
                        restart_now = restart_section(ui, r, &mut st.restart_asked);
                    }
                    if let Some(s) = st.shell.as_mut().filter(|s| s.windows) {
                        ui.add_space(14.0);
                        shell_section(ui, s);
                    }
                } else if st.page == Page::Speech {
                    speech_section(ui, &mut st.speech, st.voices.as_ref(), st.speech_models.as_ref());
                    if st.speech.converse && st.speech.hands_free {
                        ui.add_space(8.0);
                        clip_action = duplex_section(ui, &mut st.speech, recording, &local_voice);
                    }
                    ui.add_space(8.0);
                    speech_devices(ui, &st.speech, st.audio.as_ref(), can_close);
                } else if st.page == Page::Projects {
                    project_action = projects_section(
                        ui,
                        &project_rows,
                        &mut st.project_filter,
                        &mut st.renaming,
                        &mut st.deploying,
                        default_level,
                        judge_default,
                        server_work,
                        &lost_nodes,
                    );
                } else if !can_close && st.place == Where::Remote {
                    hint(ui, "Connect to a server to set up its agents.");
                } else if let Some(e) = &st.agent_error {
                    section(ui, "native agent", "set on the server", |ui| status(ui, false, e));
                } else if !st.loaded {
                    section(ui, "native agent", "set on the server", |ui| {
                        hint(ui, if st.asking_agent { "asking the server" } else { "connect to a server to set up its agents" });
                    });
                } else if st.page == Page::Agent {
                let main_list = main_list.as_ref();
                section(ui, "model server", "any OpenAI compatible endpoint", |ui| {
                    row_help(ui, "address", "The base URL, ending in /v1 for most servers.", |ui| {
                        let r = field(ui, &mut st.model.url, "http://localhost:11434/v1");
                        if r.changed() {
                            st.models = None;
                        }
                        if r.lost_focus() && st.models.is_none() && !st.asking && !st.model.url.trim().is_empty() {
                            probe = true;
                        }
                    });
                    let explain = if st.model.has_key {
                        "Sent as a bearer token. A key is saved; leave this empty to keep it."
                    } else {
                        "Sent as a bearer token. Leave empty if the server needs none."
                    };
                    row_help(ui, "key", explain, |ui| {
                        let r = secret(ui, &mut st.model.key);
                        if r.changed() {
                            st.models = None;
                        }
                        if r.lost_focus() && st.models.is_none() && !st.asking && !st.model.url.trim().is_empty() {
                            probe = true;
                        }
                    });
                    row(ui, "model", |ui| match &st.models {
                        Some(Ok(list)) if !list.is_empty() => {
                            let w = (ui.available_width() - 96.0).max(120.0);
                            ui.allocate_ui(Vec2::new(w, KEY_H), |ui| {
                                ModelPicker::new("settings", list).show(ui, &mut st.model.model);
                            });
                            probe = ui
                                .add(Key::new("refresh").outline(VALUE).enabled(!st.asking))
                                .clicked();
                        }
                        _ => {
                            field_then(ui, &mut st.model.model, "model name", 130.0, |ui| {
                                probe = ui
                                    .add(Key::new(if st.asking { "asking" } else { "list models" }).outline(VALUE).enabled(!st.asking && !st.model.url.trim().is_empty()))
                                    .clicked();
                            });
                        }
                    });
                    row_help(
                        ui,
                        "max steps",
                        "Model calls in one turn before the agent pauses and waits for you to say continue.",
                        |ui| {
                            ui.add(egui::DragValue::new(&mut st.model.steps).range(1..=100_000).speed(10));
                        },
                    );
                    row_help(
                        ui,
                        "compact at",
                        "Summarise a chat and start it afresh once its context is this full, in percent. 0 never does. Only the native agent needs this; the others manage their own.",
                        |ui| {
                            ui.add(egui::DragValue::new(&mut st.model.compact_at).range(0..=100).suffix("%"));
                        },
                    );
                    row_help(
                        ui,
                        "fold after idle",
                        "Seconds a chat sits idle before its oldest part is folded into a summary, kept under the provider's prompt cache lifetime of about 5 minutes. 0 never does.",
                        |ui| {
                            ui.add(egui::DragValue::new(&mut st.model.fold_idle_secs).range(0..=3600).suffix(" s"));
                        },
                    );
                    row_help(
                        ui,
                        "fold at",
                        "Fold an idle chat once its context is this full, in percent.",
                        |ui| {
                            ui.add(egui::DragValue::new(&mut st.model.fold_at).range(0..=100).suffix("%"));
                        },
                    );
                    row_help(
                        ui,
                        "fold keeps",
                        "The share of the conversation a fold leaves as it was, newest first, in percent.",
                        |ui| {
                            ui.add(egui::DragValue::new(&mut st.model.fold_keep).range(10..=90).suffix("%"));
                        },
                    );
                    row_help(ui, "max tokens", MAX_TOKENS_HELP, |ui| {
                        ui.add(egui::DragValue::new(&mut st.model.max_tokens).range(0..=10_000_000).speed(100).custom_formatter(|n, _| if n == 0.0 { "server default".to_string() } else { format!("{n}") }));
                    });
                    row_help(ui, "thinking", EFFORT_HELP, |ui| {
                        effort_input(ui, "effort-main", &mut st.model.effort, "server default");
                    });
                    match &st.models {
                        Some(Err(e)) => status(ui, false, e),
                        Some(Ok(l)) => status(ui, true, &format!("{} models on the server", l.len())),
                        None => {}
                    }
                });
                ui.add_space(8.0);
                hint(ui, "Saved on the server and used by every new turn of the native agent. Other agents keep their own settings.");
                ui.add_space(14.0);
                section(
                    ui,
                    "model levels",
                    "what switch_model and /model low|medium|high move a worker chat to",
                    |ui| {
                        let own = st.model.url.trim().to_string();
                        let levels = [
                            ("low", &mut st.model.low, "cheap and quick, for mechanical work"),
                            ("medium", &mut st.model.medium, "the usual"),
                            ("high", &mut st.model.high, "slow and strong, for the hard parts"),
                        ];
                        for (name, level, about) in levels {
                            row_help(ui, name, about, |ui| {
                                let list = level.url.trim().is_empty().then_some(main_list).flatten();
                                model_input(ui, &format!("level-{name}"), &mut level.model, "not set", list);
                            });
                            row_help(
                                ui,
                                "  server",
                                "Empty uses the native agent's server and key. A server of its own never gets the native agent's key.",
                                |ui| {
                                    field(ui, &mut level.url, &own);
                                },
                            );
                            row_help(ui, "  thinking", EFFORT_HELP, |ui| {
                                effort_input(ui, &format!("effort-{name}"), &mut level.effort, "same as the agent");
                            });
                            if !level.url.trim().is_empty() {
                                let explain = if level.has_key {
                                    "A key is saved; leave this empty to keep it."
                                } else {
                                    "Only sent to this server. Leave empty if it needs none."
                                };
                                row_help(ui, "  key", explain, |ui| {
                                    secret(ui, &mut level.key);
                                });
                            }
                        }
                    },
                );
                ui.add_space(8.0);
                hint(ui, "Worker agents can call switch_model to go up a level for hard work and down for easy work. A level with no model is left out. In a worker chat, /model high does the same by hand, and /model with nothing goes back to the default. The supervisor never switches: it always runs on the supervisor model chosen per provider, or the supervisor setting under providers (high by default).");
                if let Some(ws) = &st.web_search {
                    ui.add_space(14.0);
                    web_test = web_search_section(ui, ws, st.web_test.as_ref(), st.web_testing);
                }
                } else if st.title_loaded {
                    section(
                        ui,
                        "chat titles",
                        "a small model names each chat once the agent has answered",
                        |ui| {
                            row_help(ui, "titles", "Turn this off to keep the first words of each chat as its title.", |ui| {
                                ui.checkbox(&mut st.title.enabled, "name chats with a model");
                            });
                            row_help(
                                ui,
                                "address",
                                "Empty uses the native agent's server above. Any OpenAI compatible endpoint works, so a small one beside the big one is ideal.",
                                |ui| {
                                    let r = field(ui, &mut st.title.url, "same as the native agent");
                                    if r.changed() {
                                        st.title_models = None;
                                    }
                                    if r.lost_focus() && st.title_models.is_none() && !st.title_asking {
                                        probe_title = true;
                                    }
                                },
                            );
                            let explain = if st.title.has_key {
                                "Sent as a bearer token. A key is saved; leave this empty to keep it."
                            } else {
                                "Only sent to the address above. Empty uses the native agent's key when the address is empty too."
                            };
                            row_help(ui, "key", explain, |ui| {
                                let r = secret(ui, &mut st.title.key);
                                if r.changed() {
                                    st.title_models = None;
                                }
                            });
                            row(ui, "model", |ui| match &st.title_models {
                                Some(Ok(list)) if !list.is_empty() => {
                                    let w = (ui.available_width() - 96.0).max(120.0);
                                    ui.allocate_ui(Vec2::new(w, KEY_H), |ui| {
                                        ModelPicker::new("settings-title", list).show(ui, &mut st.title.model);
                                    });
                                    probe_title = ui
                                        .add(Key::new("refresh").outline(VALUE).enabled(!st.title_asking))
                                        .clicked();
                                }
                                _ => {
                                    field_then(ui, &mut st.title.model, "same as the native agent", 130.0, |ui| {
                                        probe_title = ui
                                            .add(Key::new(if st.title_asking { "asking" } else { "list models" }).outline(VALUE).enabled(!st.title_asking))
                                            .clicked();
                                    });
                                }
                            });
                            match &st.title_models {
                                Some(Err(e)) => status(ui, false, e),
                                Some(Ok(l)) => status(ui, true, &format!("{} models on the server", l.len())),
                                None => {}
                            }
                        },
                    );
                    ui.add_space(8.0);
                    hint(ui, "/title in a chat asks for a new title, and /title with words sets it yourself.");
                } else {
                    hint(ui, "asking the server");
                }
                });
                footer(ui, |ui| {
                    let server_ok = st.place == Where::Local
                        || (!st.url.trim().is_empty() && !st.token.trim().is_empty());
                    let agent_ok = !st.loaded
                        || (!st.model.url.trim().is_empty() && !st.model.model.trim().is_empty());
                    save = ui
                        .add(Key::new("save").solid(READOUT).enabled(server_ok && agent_ok).min_width(100.0))
                        .clicked();
                    if can_close {
                        close = ui.add(Key::new("cancel").outline(VALUE).min_width(100.0)).clicked();
                    }
                });
            });
        if m.should_close() && can_close {
            close = true;
        }
        save |= std::mem::take(&mut self.save_requested);
        if providers {
            self.open_onboarding();
            return;
        }
        if std::mem::take(&mut st.scan) {
            let ctx = ctx.clone();
            self.scanner = Some(crate::scan::Scanner::start(move || ctx.request_repaint()));
        }
        match project_action {
            Some(ProjectAction::Remove(id, name)) => {
                self.confirm = Some(Confirm::Project(id, name));
            }
            Some(ProjectAction::Rename(id, name)) => {
                if let Some(c) = &mut self.client {
                    c.update_project(
                        id,
                        &agentbench_core::ProjectPatch { name: Some(name), ..Default::default() },
                    );
                }
            }
            Some(ProjectAction::Vision(id)) => self.open_vision(id),
            Some(ProjectAction::Work(id)) => self.open_work(id),
            Some(ProjectAction::Notes(id)) => {
                self.notes_view = Some((id, Vec::new()));
                if let Some(c) = &mut self.client {
                    c.notes(id);
                }
            }
            Some(ProjectAction::Rescan(id)) => {
                if let Some(c) = &mut self.client {
                    c.sync_project(id);
                }
            }
            Some(ProjectAction::NewWorktree(id)) => {
                self.new_worktree = Some((id, String::new()));
            }
            Some(ProjectAction::RemoveWorktree(w)) => {
                self.confirm = Some(Confirm::Worktree(w.id, w.label(), w.missing));
            }
            Some(ProjectAction::Level(id, level)) => self.set_project_level(id, level),
            Some(ProjectAction::JudgeDefault(on)) => self.set_judge_unset_goals(on),
            Some(ProjectAction::Judge(id, on)) => self.set_project_judge(id, on),
            Some(ProjectAction::Risky(id, risky)) => self.set_project_risky(id, risky),
            Some(ProjectAction::Deploy(id, deploy)) => {
                self.patch_project(id, agentbench_core::ProjectPatch { deploy: Some(deploy), ..Default::default() });
            }
            Some(ProjectAction::DefaultLevel(level)) => self.set_default_level(level),
            None => {}
        }
        if restart_now
            && let (Some(c), Some(r)) = (&mut self.client, st.restart.as_ref())
        {
            c.set_restart_settings(r);
            c.restart_server(r.drain_secs);
            self.notice = Some((true, format!("the server restarts once running turns reach their next tool boundary; a tool call is cut after {} s", r.drain_secs)));
        }
        if web_test && !st.web_testing {
            st.web_testing = true;
            st.web_test = None;
            if let Some(c) = &mut self.client {
                c.test_web_search(Vec::new());
            }
        }
        if let Some(start) = clip_action {
            match self.voice_clip(ctx, start) {
                Ok(Some(path)) => {
                    st.speech.duplex_voice = path;
                    self.notice = Some((true, "voice clip kept; it is used from the next hands free session".into()));
                }
                Ok(None) => {}
                Err(e) => self.notice = Some((false, e)),
            }
        }
        if probe {
            st.asking = true;
            if let Some(c) = &mut self.client {
                c.models(&st.model);
            }
        }
        if probe_title {
            st.title_asking = true;
            if let Some(c) = &mut self.client {
                c.title_models(&st.title);
            }
        }
        // Only this device uses it, so it is kept as it is typed rather than on save.
        self.thinking = st.thinking;
        self.issues_first = st.issues_first;
        if self.frame_stats != st.frame_stats {
            self.frame_stats = st.frame_stats;
            crate::probe::enable(st.frame_stats);
        }
        if self.alerts != st.alerts || self.alerts_managed != st.alerts_managed {
            self.alerts = st.alerts;
            self.alerts_managed = st.alerts_managed;
            self.sync_alerts();
        }
        if self.external != st.external.trim() {
            self.external = st.external.trim().to_string();
            ctx.request_repaint();
        }
        if save {
            self.speech = st.speech.clone();
            let named = st.server_name.trim();
            let named = if named.is_empty() { "this server" } else { named };
            let mut icon_error = None;
            for r in st.servers.iter_mut() {
                if let Some(e) = crate::app::bar::keep_icon(&mut r.icon) {
                    icon_error.get_or_insert(format!("icon for {}: {e}", r.name));
                }
            }
            if let Some(e) = icon_error {
                self.notice = Some((false, e));
                self.settings = Some(st);
                return;
            }
            if st.servers != self.servers || named != self.server_name {
                self.servers = st.servers.clone();
                self.server_name = named.to_string();
                self.sync_servers();
            }
            if st.face != self.face {
                self.face = st.face.clone();
                self.load_fonts(ctx);
            }
            if st.loaded
                && let Some(c) = &mut self.client
            {
                if st.supervisor_loaded {
                    c.set_supervisor_model(&st.supervisor_model);
                }
                if let Some(r) = &st.restart {
                    c.set_restart_settings(r);
                }
                if let Some(s) = st.shell.as_ref().filter(|s| s.windows) {
                    c.set_shell_settings(s);
                }
                if st.title_loaded {
                    c.set_title(&st.title);
                }
                c.set_model(&st.model);
            }
            if self.server_changed(&st) {
                let server = Server::new(st.url.trim(), st.token.trim()).pinned(st.pin.trim());
                match st.place {
                    Where::Local => {
                        self.remote = false;
                        self.start_local(ctx);
                    }
                    Where::Remote => {
                        self.remote = true;
                        self.connect_to(ctx, server);
                    }
                }
                return;
            }
            if st.loaded {
                self.settings = Some(st);
            }
            return;
        }
        if !close {
            self.settings = Some(st);
        }
    }
}

pub(super) fn web_search_section(
    ui: &mut Ui,
    ws: &agentbench_core::WebSearchStatus,
    test: Option<&Result<agentbench_core::WebSearchTestResult, String>>,
    testing: bool,
) -> bool {
    let mut go = false;
    section(ui, "web search", "what web_search asks, in this order", |ui| {
        note(
            ui,
            format!("Keyed providers answer first, then GitHub, Hugging Face and the other developer sites when the query names code or a model, then the keyless scrapers. Results that do not mention the query are dropped. Add providers and keys under {}; keys are read from the environment or a file, never the config.", ws.configured_in),
            LEGEND,
        );
        let narrow = ui.ctx().content_rect().width() < 720.0;
        for p in &ws.providers {
            let asked = p.ok + p.junk + p.empty + p.failed;
            let state = if !p.problem.is_empty() {
                p.problem.strip_prefix(&format!("{} ", p.name)).unwrap_or(&p.problem).to_string()
            } else if asked == 0 {
                "ready, not used yet".to_string()
            } else {
                let mut s = format!("{} relevant, {} junk, {} empty, {} failed, {} ms", p.ok, p.junk, p.empty, p.failed, p.avg_ms);
                if !p.last_error.is_empty() {
                    s.push_str(&format!("; last error {}", p.last_error));
                }
                s
            };
            let good = p.problem.is_empty() && !p.dead;
            let label = format!("{} ({})", p.name, p.group);
            if narrow {
                ui.add(egui::Label::new(egui_bench::text::legend(&label)).wrap());
                status(ui, good, &state);
            } else {
                row(ui, &label, |ui| status(ui, good, &state));
            }
        }
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            let k = ui.add(Key::new(if testing { "testing" } else { "test search" }).outline(VALUE).enabled(!testing));
            k.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, !testing, "test search"));
            go = k.clicked();
            note(ui, "Runs the queries that used to return junk through every provider.", LEGEND);
        });
        match test {
            Some(Err(e)) => status(ui, false, e),
            Some(Ok(r)) => {
                let mut names: Vec<&str> = Vec::new();
                for row in &r.rows {
                    if !names.contains(&row.provider.as_str()) {
                        names.push(&row.provider);
                    }
                }
                for name in names {
                    let rows: Vec<&agentbench_core::WebSearchTestRow> = r.rows.iter().filter(|x| x.provider == name).collect();
                    let failed = rows.iter().find(|x| !x.error.is_empty());
                    let relevant = rows.iter().filter(|x| x.relevant > 0).count();
                    let score = rows.iter().map(|x| x.best).sum::<f32>() / rows.len().max(1) as f32;
                    let summary = match failed {
                        Some(f) if relevant == 0 => f.error.clone(),
                        _ => format!("relevant for {relevant} of {} queries, score {:.0}%", rows.len(), score * 100.0),
                    };
                    let good = relevant * 2 >= rows.len() && relevant > 0;
                    if narrow {
                        ui.add(egui::Label::new(egui_bench::text::legend(name)).wrap());
                        status(ui, good, &summary);
                    } else {
                        row(ui, name, |ui| status(ui, good, &summary));
                    }
                }
            }
            None => {}
        }
    });
    go
}

pub(super) fn shell_section(ui: &mut Ui, s: &mut agentbench_core::ShellSettings) {
    section(ui, "shell", "which shell the bash tool runs commands in on this server", |ui| {
        row_help(ui, "shell", "PowerShell is the default. Windows has no sandbox, so commands run open. Git Bash is used only when you pick it and it is installed at C:\\Program Files\\Git\\bin\\bash.exe; WSL is never used.", |ui| {
            ui.horizontal_wrapped(|ui| {
                for name in std::iter::once("").chain(s.choices.iter().map(String::as_str).filter(|n| *n != "bash")) {
                    let label = if name.is_empty() { "default" } else { name };
                    if tap_toggle(ui, label, s.shell == name).clicked() {
                        s.shell = name.to_string();
                    }
                }
            });
        });
    });
}

pub(super) fn restart_section(ui: &mut Ui, r: &mut agentbench_core::RestartSettings, asked: &mut bool) -> bool {
    let mut go = false;
    section(ui, "restart", "restart the server without cutting running turns", |ui| {
        row_help(ui, "drain", "Seconds a restart waits for running turns to finish. A turn still running after that is interrupted and resumed when the server is back.", |ui| {
            ui.add(egui::DragValue::new(&mut r.drain_secs).range(0..=3600).suffix(" s"));
        });
        row_help(ui, "agents", "Let the supervisor restart the server without asking you each time.", |ui| {
            let label = if r.supervisor_may_restart { "may restart" } else { "asks first" };
            let t = tap_toggle(ui, label, r.supervisor_may_restart);
            t.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, r.supervisor_may_restart, "supervisor may restart"));
            if t.clicked() {
                r.supervisor_may_restart = !r.supervisor_may_restart;
            }
        });
        ui.horizontal_wrapped(|ui| {
            if *asked {
                note(ui, "Restart once running turns finish?", LEGEND);
                let yes = ui.add(Key::new("yes, restart").solid(READOUT));
                yes.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "yes, restart"));
                if yes.clicked() {
                    go = true;
                    *asked = false;
                }
                if ui.add(Key::new("no").outline(VALUE)).clicked() {
                    *asked = false;
                }
            } else {
                let k = ui.add(Key::new("restart server").outline(VALUE));
                k.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "restart server"));
                if k.clicked() {
                    *asked = true;
                    k.scroll_to_me(Some(egui::Align::Center));
                }
            }
        });
    });
    go
}

pub(super) fn server_section(ui: &mut Ui, st: &mut Settings, has_local: bool) {
    section(ui, "server", "where agentbench runs its agents", |ui| {
        if has_local {
            segments(
                ui,
                &mut st.place,
                &[(Where::Local, "this machine", None), (Where::Remote, "remote", None)],
            );
            ui.add_space(8.0);
        }
        match st.place {
            Where::Local => note(
                ui,
                "Agentbench starts its server in the background on this machine and keeps it running after the window closes, so agents carry on working.",
                LEGEND,
            ),
            Where::Remote => {
                if crate::scan::available() {
                    let key = ui.add(
                        Key::new("scan a code").solid(READOUT).min_width(ui.available_width()),
                    );
                    key.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, "scan a code")
                    });
                    if key.clicked() {
                        st.scan = true;
                    }
                    hint(
                        ui,
                        "Scan the code in agentbench's settings on your computer, under pair a phone.",
                    );
                    ui.add_space(6.0);
                }
                row_help(
                    ui,
                    "address",
                    "Where the server listens, through whatever tunnel or DNAT you put in front of it.",
                    |ui| {
                        let r = field(ui, &mut st.url, "https://agentbench.example.com");
                        // A pairing link pasted here fills in the address and the token.
                        if r.changed()
                            && let Some(p) = agentbench_core::pairing::Pairing::parse(&st.url)
                        {
                            st.url = p.url;
                            st.token = p.token;
                            st.pin = p.fp;
                        }
                    },
                );
                row_help(ui, "token", "Printed by `agentbench token` on that machine.", |ui| {
                    secret(ui, &mut st.token);
                });
            }
        }
    });
}

pub(super) fn servers_section(ui: &mut Ui, st: &mut Settings) {
    section(ui, "workspaces", "other agentbench servers shown in this window", |ui| {
        note(
            ui,
            "Each workspace is an ordinary agentbench server with its own projects, chats, supervisor and keys. Pick one in the bar on the left, or see them all together.",
            LEGEND,
        );
        let status = st.server_status.clone();
        let line = |slot: u32| status.iter().find(|(s, _, _)| *s == slot).cloned();
        row(ui, "this workspace", |ui| {
            field(ui, &mut st.server_name, "name");
        });
        if let Some((_, up, text)) = line(0) {
            crate::app::widgets::server_status(ui, up, &text);
        }
        let mut remove = None;
        for r in st.servers.iter_mut() {
            ui.add_space(6.0);
            row(ui, "name", |ui| {
                field(ui, &mut r.name, "workstation");
            });
            row(ui, "address", |ui| {
                if field(ui, &mut r.url, "https://agentbench.example.com").changed() {
                    r.take_link();
                }
            });
            row(ui, "token", |ui| {
                secret(ui, &mut r.token);
            });
            let state = agentbench_core::pin::trust_of(&r.url, &r.pin);
            note(ui, state.label(), if state.warns() { FAULT } else { LEGEND });
            if !r.pin.is_empty() {
                row_help(ui, "pinned", "The certificate fingerprint this workspace must present. Clear it to use system roots.", |ui| {
                    field(ui, &mut r.pin, "AB:CD:...");
                });
            }
            row_help(ui, "icon", crate::app::bar::ICON_HINT, |ui| {
                if let Some(p) = crate::app::bar::take_picked_icon(r.slot) {
                    r.icon = p;
                }
                field(ui, &mut r.icon, "/path/to/icon.png");
            });
            crate::app::bar::pick_icon_button(ui, r.slot);
            if let Some(e) = crate::app::bar::icon_problem(&r.icon) {
                note(ui, e, FAULT);
            }
            if let Some((_, up, text)) = line(r.slot) {
                crate::app::widgets::server_status(ui, up, &text);
                if let Some((_, got)) = agentbench_core::pin::mismatch(&text) {
                    note(ui, "Type the token again to trust the new certificate.", LEGEND);
                    let typed = st.retrust.entry(r.slot).or_default();
                    row(ui, "token again", |ui| {
                        secret(ui, typed).widget_info(|| egui::WidgetInfo::labeled(egui::Role::PasswordInput, true, "token again"));
                    });
                    let key = ui.add(Key::new("trust new certificate").outline(VALUE).id_salt(("retrust", r.slot)));
                    if key.clicked() && !typed.trim().is_empty() && typed.trim() == r.token.trim() {
                        r.pin = got;
                        typed.clear();
                    }
                }
            }
            let key = ui.add(Key::new("remove workspace").outline(FAULT).id_salt(("remove-server", r.slot)));
            if key.clicked() {
                remove = Some(r.slot);
            }
        }
        if let Some(slot) = remove {
            st.servers.retain(|r| r.slot != slot);
        }
        ui.add_space(6.0);
        let add = ui.add(Key::new("add workspace").outline(VALUE));
        if add.clicked() {
            let slot = st.servers.iter().map(|r| r.slot).max().unwrap_or(0) + 1;
            st.servers.push(Remote {
                slot,
                name: format!("server {slot}"),
                url: String::new(),
                token: String::new(),
                icon: String::new(),
                pin: String::new(),
            });
        }
    });
}

/// A code for a phone to scan, which holds the server's address and token.
pub(super) fn pair_section(ui: &mut Ui, st: &mut Settings) {
    section(ui, "pair a phone", "scan to connect", |ui| {
        row_help(
            ui,
            "external address",
            "Where a phone reaches this server from outside this machine: a public address, a tunnel, or the machine's address on your network. Kept on this device.",
            |ui| {
                field(ui, &mut st.external, "https://agentbench.example.com");
            },
        );
        match pairing_of(st) {
            Some(p) => {
                ui.add_space(8.0);
                ui.vertical_centered(|ui| {
                    let side = 220.0_f32.min(ui.available_width());
                    ui.allocate_ui(Vec2::splat(side), |ui| {
                        // A white card with room round the code, as scanners need.
                        if let Ok(code) = egui_qr::QrCodeWidget::from_data(p.link().as_bytes()) {
                            ui.add(code.quiet_zone(3.0));
                        }
                    });
                });
                ui.add_space(6.0);
                hint(
                    ui,
                    "Scan it with the phone's camera and open it in agentbench. The code holds the server's token, so keep it to yourself.",
                );
            }
            None if st.pair_token.is_empty() => {
                hint(ui, "Connect to a server first: the code carries its token.");
            }
            None => hint(ui, "Give the address a phone reaches this server at to get a code."),
        }
    });
}

/// What the pairing code says: the external address, or the connected server's when that one is
/// not just this machine, with the connected server's token.
pub(super) fn pairing_of(st: &Settings) -> Option<agentbench_core::pairing::Pairing> {
    let given = st.external.trim();
    let url = if !given.is_empty() {
        given.to_string()
    } else if !is_loopback(&st.pair_url) {
        st.pair_url.trim().to_string()
    } else {
        return None;
    };
    (!st.pair_token.trim().is_empty() && !url.is_empty())
        .then(|| agentbench_core::pairing::Pairing { url, token: st.pair_token.trim().to_string(), ..Default::default() })
}

pub(super) fn is_loopback(url: &str) -> bool {
    let host = agentbench_core::host_of(url);
    let host = host.rsplit_once(':').map_or(host.as_str(), |(h, _)| h);
    host.is_empty() || matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1" | "0.0.0.0")
}

pub(super) struct LocalVoice {
    pub gpus: Result<Vec<crate::voice::engine::Gpu>, String>,
    pub program: Result<(std::path::PathBuf, String), String>,
    pub running: Option<String>,
}

fn toggle_row(ui: &mut Ui, label: &str, help: &str, on: &mut bool) {
    row_help(ui, label, help, |ui| {
        let was = *on;
        let t = tap_toggle(ui, if was { "on" } else { "off" }, was);
        t.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, was, label));
        if t.clicked() {
            *on = !was;
        }
    });
}

fn local_voice_rows(ui: &mut Ui, sp: &mut crate::voice::Settings, local: &LocalVoice) {
    use crate::voice::engine::{NEED_MIB, choose_gpu, gb};
    let default_dir = crate::voice::default_model_dir();
    row_help(
        ui,
        "model folder",
        "Where Haru-4B was downloaded, with config.json and model.safetensors. Empty uses the Hugging Face cache, or ~/models/Haru-4B.",
        |ui| {
            field(ui, &mut sp.duplex_path, &default_dir.display().to_string());
        },
    );
    match crate::voice::model_problem(&sp.duplex_dir()) {
        Some(p) => status(ui, false, &p),
        None => status(ui, true, &format!("model found in {}", sp.duplex_dir().display())),
    }
    row_help(
        ui,
        "GPU",
        "The card the voice model loads on. It needs about 16 GB free. Auto picks the card with the most free memory.",
        |ui| match &local.gpus {
            Ok(gpus) => {
                let mut options = vec![(String::new(), "auto".to_string())];
                options.extend(gpus.iter().map(|g| {
                    (g.index.to_string(), format!("GPU {}, {}, {} free", g.index, g.name, gb(g.free_mib)))
                }));
                choice_fit(ui, "duplex-gpu", &mut sp.duplex_gpu, options);
            }
            Err(e) => {
                Line::new().value(e).size(12.0).show(ui);
            }
        },
    );
    if let Some(r) = &local.running {
        status(ui, true, r);
    } else if let Ok(gpus) = &local.gpus {
        match choose_gpu(gpus, sp.duplex_gpu(), NEED_MIB) {
            Ok((g, why)) => status(ui, true, &format!("loads on GPU {} ({}): {why}", g.index, g.name)),
            Err(e) => status(ui, false, &e),
        }
    }
    row_help(
        ui,
        "unload after",
        "Minutes the voice model stays loaded while hands free is not listening, such as in another chat. 0 keeps it loaded.",
        |ui| {
            let mut minutes = sp.engine_idle_secs / 60;
            let drag = ui.add(egui::DragValue::new(&mut minutes).range(0..=240).suffix(" min"));
            drag.widget_info(|| egui::WidgetInfo::labeled(egui::Role::SpinButton, true, "unload after"));
            sp.engine_idle_secs = minutes * 60;
        },
    );
    match &local.program {
        Ok((_, version)) => status(ui, true, &format!("engine: {version}")),
        Err(e) => status(ui, false, e),
    }
}

pub(super) fn duplex_section(
    ui: &mut Ui,
    sp: &mut crate::voice::Settings,
    recording: bool,
    local: &LocalVoice,
) -> Option<bool> {
    let mut clip = None;
    section(ui, "duplex model", "a full duplex voice, such as Haru", |ui| {
        row_help(
            ui,
            "voice model",
            "A model that listens and speaks at once. Agentbench loads it on this machine's GPU while hands free is on. None uses speech to text and read aloud instead.",
            |ui| {
                let mut picked = if sp.duplex_local { "haru" } else { "" }.to_string();
                choice_fit(
                    ui,
                    "duplex-choice",
                    &mut picked,
                    [
                        ("haru".to_string(), format!("{} (local)", crate::voice::LOCAL_DUPLEX)),
                        (String::new(), "none, read aloud".to_string()),
                    ],
                );
                sp.duplex_local = picked == "haru";
            },
        );
        let remote = !sp.duplex_url.trim().is_empty();
        if sp.duplex_local && !remote {
            local_voice_rows(ui, sp, local);
        }
        if sp.duplex_local || remote {
            let mut mode = if sp.duplex_haru_only {
                "haru only"
            } else if sp.duplex_free {
                "haru and supervisor"
            } else {
                "read aloud"
            };
            row_help(
                ui,
                "who you talk to",
                "Haru only: talk with Haru, nothing is sent to the supervisor and its replies are not read aloud. Haru and supervisor: Haru answers in its own words and the supervisor acts on what you said. Read aloud: the model stays silent and the supervisor's replies are read aloud.",
                |ui| {
                    ui.vertical(|ui| {
                        for (id, label) in [
                            ("haru only", "Haru only"),
                            ("haru and supervisor", "Haru talks, the supervisor acts on what you said"),
                            ("read aloud", "read the supervisor's replies aloud"),
                        ] {
                            let on = mode == id;
                            let text = if on { format!("{label} (active)") } else { label.to_string() };
                            let r = ui.add(Key::new(&text).outline(if on { VALUE } else { LEGEND }));
                            r.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, on, label));
                            if r.clicked() {
                                mode = id;
                            }
                        }
                    });
                },
            );
            sp.duplex_haru_only = mode == "haru only";
            sp.duplex_free = mode != "read aloud";
            if sp.duplex_free {
                toggle_row(
                    ui,
                    "model speaks first",
                    "On: the model may greet you before you say anything. Off: nothing it says is played until you speak.",
                    &mut sp.duplex_speak_first,
                );
            }
            if mode == "read aloud" {
                toggle_row(
                    ui,
                    "replies in its voice",
                    "On: the supervisor's replies are spoken by the duplex model, which is often hard to follow. Off: they are read aloud by text to speech, and the model stays silent.",
                    &mut sp.duplex_replies,
                );
            }
            row_help(
                ui,
                "voice clip",
                "A few seconds of your chosen voice, recorded once. The model speaks in it. Up to 30 seconds is kept.",
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let label = if recording { "stop recording" } else if sp.duplex_voice.is_empty() { "record" } else { "record again" };
                        if ui.add(Key::new(label).outline(if recording { FAULT } else { VALUE })).clicked() {
                            clip = Some(!recording);
                        }
                        if !sp.duplex_voice.is_empty() && !recording {
                            Line::new().value("recorded").size(12.0).show(ui);
                        }
                        if sp.duplex_voice.is_empty() && !recording {
                            Line::new().value("needed before the model is used").size(12.0).show(ui);
                        }
                    });
                },
            );
        }
        ui.add_space(6.0);
        ui.add(egui::Label::new(egui_bench::text::legend("advanced")).wrap());
        row_help(
            ui,
            "duplex server",
            "An inference-bench server that already runs a duplex model, here or on another machine. When set it is used and nothing is loaded here.",
            |ui| {
                field(ui, &mut sp.duplex_url, "http://gpu-box:8080");
            },
        );
        if remote {
            row_help(ui, "duplex model name", "Sent as model. Empty uses the one the server has loaded.", |ui| {
                field(ui, &mut sp.duplex_model, "Haru-4B");
            });
            row_help(ui, "duplex key", "Sent as a bearer token. Leave empty if the server needs none.", |ui| {
                secret(ui, &mut sp.duplex_key);
            });
            if sp.duplex_local {
                status(ui, true, "the duplex server is set, so the local model is not loaded");
            }
        } else if sp.duplex_local {
            row_help(
                ui,
                "engine program",
                "The inference-bench-server that runs the model. Empty looks on PATH, then in ~/.cargo/bin.",
                |ui| {
                    field(ui, &mut sp.engine_program, "inference-bench-server");
                },
            );
        }
    });
    clip
}

pub(super) fn speech_section(
    ui: &mut Ui,
    sp: &mut crate::voice::Settings,
    voices: Option<&Option<Vec<(String, String)>>>,
    server_models: Option<&Option<Vec<(String, String)>>>,
) {
    use crate::voice::{LOCAL_MODELS, Mode, Voice};
    section(ui, "voice input", "kept on this device", |ui| {
        let mut options = vec![
            (Mode::Agentbench, "agentbench server", None),
            (Mode::Server, "other server", None),
        ];
        if crate::voice::settings::LOCAL {
            options.insert(0, (Mode::Local, "this device", None));
        }
        segments(ui, &mut sp.mode, &options);
        ui.add_space(8.0);
        match sp.mode {
            Mode::Local => {
                // A model picked from the server's list that this device does not have is shown as
                // the one it would actually read with.
                if sp.model != sp.local_model() {
                    sp.model = sp.local_model().to_string();
                }
                row_help(
                    ui,
                    "model",
                    "Whisper, run by the engine of the agentbench server on this machine. Downloaded the first time you speak.",
                    |ui| {
                        choice_fit(
                            ui,
                            "speech-model",
                            &mut sp.model,
                            LOCAL_MODELS.iter().map(|m| {
                                let have = if Voice::installed(m.0) { ", downloaded" } else { "" };
                                (m.0.to_string(), format!("{}, {} MB{have}", m.2, m.3))
                            }),
                        );
                    },
                );
            }
            Mode::Agentbench => {
                row_help(
                    ui,
                    "model",
                    "The model the agentbench server reads with. It downloads it the first time, and runs it on its GPU when it was built with CUDA.",
                    |ui| match server_models {
                        Some(Some(list)) if !list.is_empty() => {
                            choice_fit(
                                ui,
                                "speech-model-server",
                                &mut sp.model,
                                list.iter().cloned(),
                            );
                        }
                        // An older server that cannot list them still reads with any of these.
                        Some(_) => {
                            choice_fit(
                                ui,
                                "speech-model-server",
                                &mut sp.model,
                                LOCAL_MODELS
                                    .iter()
                                    .map(|m| (m.0.to_string(), format!("{}, {} MB", m.2, m.3))),
                            );
                        }
                        None => {
                            Line::new().value("asking the server").size(12.0).show(ui);
                        }
                    },
                );
                hint(
                    ui,
                    "Speech is sent to the agentbench server you are connected to, with the same token. Nothing leaves your network unless that server does.",
                );
            }
            Mode::Server => {
                row_help(
                    ui,
                    "address",
                    "Any server with an OpenAI style /v1/audio/transcriptions: OpenAI, Groq, faster-whisper-server, whisper.cpp.",
                    |ui| {
                        field(ui, &mut sp.url, "http://localhost:8000/v1");
                    },
                );
                row_help(
                    ui,
                    "key",
                    "Sent as a bearer token. Leave empty if the server needs none.",
                    |ui| {
                        secret(ui, &mut sp.key);
                    },
                );
                row_help(ui, "model", "Sent as the model name. Empty sends whisper-1.", |ui| {
                    field(ui, &mut sp.server_model, "whisper-1");
                });
            }
        }
        row_help(
            ui,
            "lang",
            "The language you speak, as a code such as en. Sent with every take so Whisper cannot guess another language from noise. Empty lets Whisper guess.",
            |ui| {
                field(ui, &mut sp.language, "en");
            },
        );
        row_help(
            ui,
            "hold to talk",
            "Hold the speak button while you talk and let go to send. Slide off the button to cancel. Off: tap to start, and it stops when you go quiet.",
            |ui| {
                let on = sp.hold_to_talk;
                let t = tap_toggle(ui, if on { "on" } else { "off" }, on);
                t.widget_info(|| {
                    egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, "hold to talk")
                });
                if t.clicked() {
                    sp.hold_to_talk = !on;
                }
            },
        );
        row_help(
            ui,
            "auto send",
            "After a take is turned into text, send it by itself once the countdown ends. Tap the draft or type to cancel. Never sends commands starting with /, empty text or silence. Off: you press send.",
            |ui| {
                let on = sp.auto_send;
                let t = tap_toggle(ui, if on { "on" } else { "off" }, on);
                t.widget_info(|| {
                    egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, "auto send")
                });
                if t.clicked() {
                    sp.auto_send = !on;
                }
            },
        );
        if sp.auto_send {
            row_help(
                ui,
                "auto send delay",
                "Seconds to wait before sending, 1 to 30. A few seconds is enough to read the text; raise it to leave more time to cancel.",
                |ui| {
                    let drag = ui.add(
                        egui::DragValue::new(&mut sp.auto_send_secs)
                            .range(crate::voice::AUTO_SEND_SECS)
                            .suffix(" s"),
                    );
                    drag.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::Role::SpinButton,
                            true,
                            "auto send delay",
                        )
                    });
                },
            );
        }
        row_help(
            ui,
            "quiet before it stops",
            "Seconds of quiet that end a take when hold to talk is off. Hold to talk never stops on quiet. 1 to 15.",
            |ui| {
                ui.add(
                    egui::Slider::new(&mut sp.hang_secs, crate::voice::HANG_RANGE)
                        .suffix(" s")
                        .step_by(0.5),
                );
            },
        );
        if let Some(p) = sp.problem() {
            status(ui, false, p);
        }
    });
    ui.add_space(8.0);
    section(ui, "conversation", "talk to the supervisor, kept on this device", |ui| {
        row_help(
            ui,
            "voice mode",
            "Press the talk key in the supervisor chat, speak, and its reply is read aloud a sentence at a time. Press the key again while it talks to cut it off. Audio is never stored.",
            |ui| {
                let on = sp.converse;
                let t = tap_toggle(ui, if on { "on" } else { "off" }, on);
                t.widget_info(|| {
                    egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, "voice mode")
                });
                if t.clicked() {
                    sp.converse = !on;
                }
            },
        );
        if sp.converse {
            row_help(
                ui,
                "hands free",
                "Keep the microphone open while the supervisor chat is open. Speak and it listens by itself; speak over a reply to cut it off. Needs headphones, or echo cancelling, so the reply does not feed back. Press the talk key to pause it.",
                |ui| {
                    let on = sp.hands_free;
                    let t = tap_toggle(ui, if on { "on" } else { "off" }, on);
                    t.widget_info(|| {
                        egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, "hands free")
                    });
                    if t.clicked() {
                        sp.hands_free = !on;
                    }
                },
            );
        }
        if sp.converse && sp.hands_free {
            row_help(
                ui,
                "echo cancelling",
                "Takes what is being read aloud back out of the microphone, so hands free works on speakers. Off by default until it has been measured on real rooms.",
                |ui| {
                    let on = sp.echo_cancel;
                    let t = tap_toggle(ui, if on { "on" } else { "off" }, on);
                    t.widget_info(|| {
                        egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, "echo cancelling")
                    });
                    if t.clicked() {
                        sp.echo_cancel = !on;
                    }
                },
            );
            row_help(
                ui,
                "shortest speech",
                "A hands free take with less voice than this is ignored as noise, never sent. 0.25 s is the shortest speech Silero's voice detector counts. 0 to 2.",
                |ui| {
                    ui.add(
                        egui::Slider::new(&mut sp.min_speech_secs, crate::voice::MIN_SPEECH_RANGE)
                            .suffix(" s")
                            .step_by(0.05),
                    );
                },
            );
            row_help(
                ui,
                "short take",
                "A hands free take shorter than this that reads only as a phrase Whisper invents for silence (\"you\", \"thank you\") is ignored. 0 to 10.",
                |ui| {
                    ui.add(
                        egui::Slider::new(&mut sp.short_take_secs, crate::voice::SHORT_TAKE_RANGE)
                            .suffix(" s")
                            .step_by(0.5),
                    );
                },
            );
            row_help(
                ui,
                "listening through",
                "What the sound plays through, when this machine cannot tell. Asked the first time hands free starts.",
                |ui| {
                    let mut picked = match sp.headphones {
                        Some(true) => "headphones",
                        Some(false) => "speakers",
                        None => "",
                    }
                    .to_string();
                    choice_fit(
                        ui,
                        "headphones",
                        &mut picked,
                        [
                            (String::new(), "ask me".to_string()),
                            ("headphones".into(), "headphones".into()),
                            ("speakers".into(), "speakers".into()),
                        ],
                    );
                    sp.headphones = match picked.as_str() {
                        "headphones" => Some(true),
                        "speakers" => Some(false),
                        _ => None,
                    };
                },
            );
        }
        if sp.converse {
            row_help(ui, "input device", "The microphone to listen on. Empty uses the default.", |ui| {
                let mut options = vec![(String::new(), "default".to_string())];
                options.extend(crate::voice::input_devices().into_iter().map(|d| (d.clone(), d)));
                choice_fit(ui, "input-device", &mut sp.input_device, options);
            });
            row_help(
                ui,
                "talk key",
                "The key that starts and stops listening. A key name such as F9.",
                |ui| {
                    field(ui, &mut sp.talk_key, "F9");
                },
            );
            if sp.talk_key().is_none() {
                status(ui, false, "that is not a key name");
            }
        }
    });
    ui.add_space(8.0);
    section(ui, "read aloud", "the agentbench server speaks replies", |ui| {
        row_help(
            ui,
            "voice",
            "Phonon, run by the agentbench server. It downloads the model the first time you press read aloud, about 100 MB.",
            |ui| match voices {
                Some(Some(list)) if !list.is_empty() => {
                    choice_fit(ui, "reply-voice", &mut sp.reply_voice, list.iter().cloned());
                }
                Some(_) => {
                    Line::new()
                        .value("this server lists no voices: update it to read aloud")
                        .size(12.0)
                        .show(ui);
                }
                None => {
                    Line::new().value("asking the server").size(12.0).show(ui);
                }
            },
        );
    });
    ui.add_space(8.0);
    hint(
        ui,
        "The speak key beside send records from the default microphone until you press it again, then adds what you said to the message. Nothing is sent until you send it.",
    );
}

const MAX_TOKENS_HELP: &str = "The most tokens one reply may use, thinking included. A reply that runs into it is asked to carry on. 0 leaves it to the server.";

const EFFORT_HELP: &str = "How hard the model thinks, sent as reasoning_effort. Lower is faster and keeps long thinking from stalling a turn. Empty leaves it to the server.";

fn effort_input(ui: &mut Ui, id: &str, picked: &mut String, unset: &str) {
    let options = std::iter::once((String::new(), unset.to_string()))
        .chain(agentbench_core::EFFORTS.iter().map(|e| (e.to_string(), e.to_string())));
    choice_fit(ui, id, picked, options);
}

/// `choice`, but a long label is cut to the width of the box instead of widening it past the dialog.
pub(super) fn choice_fit(
    ui: &mut Ui,
    id: &str,
    picked: &mut String,
    options: impl IntoIterator<Item = (String, String)>,
) {
    let options: Vec<(String, String)> = options.into_iter().collect();
    let shown = options.iter().find(|(v, _)| v == picked).map(|(_, l)| l.clone());
    let width = ui.available_width();
    egui::ComboBox::from_id_salt(id)
        .selected_text(shown.unwrap_or_default())
        .width(width)
        .truncate()
        .show_ui(ui, |ui| {
            ui.set_max_width(width);
            for (v, label) in options {
                let on = *picked == v;
                if ui.add(egui::Button::selectable(on, label).truncate()).clicked() {
                    *picked = v;
                }
            }
        });
}

pub(super) fn appearance_section(
    ui: &mut Ui,
    face: &mut Typeface,
    installed: &Installed,
    scanning: bool,
) {
    section(ui, "appearance", "kept on this device", |ui| {
        if installed.can_choose() {
            row_help(
                ui,
                "font",
                "Any font installed here. Empty uses the system's sans-serif.",
                |ui| {
                    font_input(ui, "font-family", &mut face.family, &installed.all);
                },
            );
            row_help(
                ui,
                "code font",
                "Used for code, tool output and figures. Empty uses the system's monospace.",
                |ui| {
                    font_input(ui, "font-mono", &mut face.mono, &installed.mono);
                },
            );
        } else if scanning {
            hint(ui, "looking for installed fonts");
        } else if !cfg!(target_os = "android") {
            hint(ui, "This platform does not list its fonts, so the text keeps the built in ones.");
        }
        row_help(ui, "text size", "Scales every piece of text in the window.", |ui| {
            ui.add(
                egui::DragValue::new(&mut face.size)
                    .range(fonts::MIN..=fonts::MAX)
                    .speed(0.1)
                    .fixed_decimals(1)
                    .suffix(" pt"),
            );
        });
    });
}

pub(super) fn font_input(ui: &mut Ui, id: &str, value: &mut String, list: &[String]) {
    let w = ui.available_width();
    ui.allocate_ui(Vec2::new(w, KEY_H), |ui| {
        ModelPicker::new(id, list).noun("font").allow_empty("system default").show(ui, value);
    });
}

/// The model input: a dropdown over the server's list when there is one, else a plain field.
pub(super) fn model_input(
    ui: &mut Ui,
    id: &str,
    value: &mut String,
    hint_text: &str,
    list: Option<&Result<Vec<String>, String>>,
) {
    match list {
        Some(Ok(l)) if !l.is_empty() => {
            let w = ui.available_width();
            ui.allocate_ui(Vec2::new(w, KEY_H), |ui| {
                ModelPicker::new(id, l).allow_empty(hint_text).show(ui, value);
            });
        }
        _ => {
            field(ui, value, hint_text);
        }
    }
}

/// Where speech runs, on the voice page: the server's models, and this device's Whisper.
fn speech_devices(
    ui: &mut Ui,
    sp: &crate::voice::Settings,
    server: Option<&Option<agentbench_core::AudioStatus>>,
    connected: bool,
) {
    section(ui, "runs on", "GPU is a graphics card, CPU the processor", |ui| {
        let server_line = match (connected, server) {
            (false, _) => "not connected".to_string(),
            (true, None) => "asking".to_string(),
            (true, Some(None)) => {
                "this server is too old to say: update it to read aloud".to_string()
            }
            (true, Some(Some(a))) => {
                let used = |on: &Option<String>| match on {
                    Some(d) => d.clone(),
                    None => format!("{} when first used", a.device),
                };
                format!(
                    "read aloud on {}, voice input on {}",
                    used(&a.speaking_on),
                    used(&a.reading_on)
                )
            }
        };
        row_help(
            ui,
            "server",
            "The agentbench server. Phonon reads replies aloud and Whisper reads voice input there, through the inference-bench engine it starts on its GPU. With no free card the engine runs them on the processor, which is several times slower.",
            |ui| {
                Line::new().value(server_line).size(12.0).show(ui);
            },
        );
        if crate::voice::settings::LOCAL && sp.mode == crate::voice::Mode::Local {
            row_help(
                ui,
                "this device",
                "Whisper for voice input, read by the agentbench server on this machine through its engine.",
                |ui| {
                    Line::new().value(crate::voice::local_device()).size(12.0).show(ui);
                },
            );
        }
    });
}

enum ProjectAction {
    Remove(Id, String),
    Rescan(Id),
    Notes(Id),
    Work(Id),
    Vision(Id),
    NewWorktree(Id),
    RemoveWorktree(Worktree),
    Rename(Id, String),
    Level(Id, Option<Automation>),
    Risky(Id, Vec<Risky>),
    Deploy(Id, String),
    DefaultLevel(Automation),
    JudgeDefault(bool),
    Judge(Id, Option<bool>),
}

fn automation_rows(
    ui: &mut Ui,
    p: &agentbench_core::Project,
    default: Automation,
    deploying: &mut Option<(Id, String)>,
    action: &mut Option<ProjectAction>,
) {
    let level = p.level(default);
    let inherited = p.automation.is_none();
    let narrow = ui.ctx().content_rect().width() < 720.0;
    let body = |ui: &mut Ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let width = if narrow { ui.available_width().clamp(100.0, 170.0) } else { 170.0 };
        if let Some(l) = level_slider(ui, &format!("{} automation", p.name), level, inherited, width) {
            *action = Some(ProjectAction::Level(p.id, Some(l)));
        }
        if narrow {
            ui.end_row();
        }
        let word = if inherited { format!("{} (default)", level.label()) } else { level.label().to_string() };
        Line::new().set(word).size(11.0).tint(if inherited { READOUT_DIM } else { READOUT }).show(ui);
        if !inherited {
            let k = ui.add(Key::new("use default").outline(VALUE).id_salt(("default", p.id)));
            k.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{} use default", p.name)));
            if k.clicked() {
                *action = Some(ProjectAction::Level(p.id, None));
            }
        }
    };
    if narrow {
        ui.add(egui::Label::new(egui_bench::text::legend("automation")).wrap());
        ui.horizontal_wrapped(body);
    } else {
        row_help(ui, "automation", "What the supervisor may do here without asking. Above this it proposes instead.", body);
    }
    hint(ui, level.about());
    row_help(
        ui,
        "risky actions",
        "Only run at full auto, and only the ones switched on here. Off by default.",
        |ui| {
            ui.horizontal_wrapped(|ui| {
                for r in Risky::ALL {
                    let on = p.risky.contains(&r);
                    let t = tap_toggle(ui, r.label(), on);
                    t.widget_info(|| {
                        egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, format!("{} {}", p.name, r.label()))
                    });
                    if t.clicked() {
                        let mut next: Vec<Risky> = p.risky.iter().copied().filter(|x| *x != r).collect();
                        if !on {
                            next.push(r);
                        }
                        *action = Some(ProjectAction::Risky(p.id, next));
                    }
                }
            });
        },
    );
    if level != Automation::FullAuto && !p.risky.is_empty() {
        hint(ui, "These stay off until the project is at full auto.");
    }
    match deploying.as_mut().filter(|(id, _)| *id == p.id) {
        Some((id, text)) => {
            let id = *id;
            let mut done = false;
            let mut save = false;
            row(ui, "deploy", |ui| {
                field_then(ui, text, "command run from the main checkout", 150.0, |ui| {
                    save = ui.add(Key::new("save").solid(READOUT).id_salt(("deploy-save", id))).clicked();
                    if ui.add(Key::new("cancel").outline(VALUE).id_salt(("deploy-cancel", id))).clicked() {
                        done = true;
                    }
                });
            });
            if save {
                *action = Some(ProjectAction::Deploy(id, text.trim().to_string()));
                done = true;
            }
            if done {
                *deploying = None;
            }
        }
        None => {
            row(ui, "deploy", |ui| {
                Line::new().set(p.deploy.as_deref().unwrap_or("not set")).size(11.0).tint(if p.deploy.is_some() { READOUT } else { LEGEND }).show(ui);
                let k = ui.add(Key::new("edit").outline(VALUE).id_salt(("deploy-edit", p.id)));
                if k.clicked() {
                    *deploying = Some((p.id, p.deploy.clone().unwrap_or_default()));
                }
            });
        }
    }
}

fn judge_row(ui: &mut Ui, p: &agentbench_core::Project, global: bool, action: &mut Option<ProjectAction>) {
    row_help(ui, "judge goalless", "Whether the supervisor judges this project's goalless issues against its vision.", |ui| {
        ui.horizontal_wrapped(|ui| {
            let choices = [(Some(true), "on".to_string()), (Some(false), "off".to_string()), (None, format!("default ({})", if global { "on" } else { "off" }))];
            for (value, word) in choices {
                let picked = p.judge_unset_goals == value;
                let t = tap_toggle(ui, &word, picked);
                t.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, picked, format!("{} judge goalless {word}", p.name)));
                if t.clicked() && !picked {
                    *action = Some(ProjectAction::Judge(p.id, value));
                }
            }
        });
    });
}

#[allow(clippy::too_many_arguments)]
fn projects_section(
    ui: &mut Ui,
    rows: &[(agentbench_core::Project, Vec<Worktree>)],
    filter: &mut String,
    renaming: &mut Option<(Id, String)>,
    deploying: &mut Option<(Id, String)>,
    default: Automation,
    judge_default: Option<bool>,
    server_work: bool,
    lost: &std::collections::HashSet<String>,
) -> Option<ProjectAction> {
    let mut action = None;
    let phone = ui.ctx().content_rect().width() < 720.0;
    section(ui, "automation", "for projects with no level of their own", |ui| {
        row_help(ui, "default", "The level every project follows until it is given its own.", |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let width = if phone { (ui.available_width() - 110.0).clamp(60.0, 170.0) } else { 170.0 };
            if let Some(l) = level_slider(ui, "default automation", default, false, width) {
                action = Some(ProjectAction::DefaultLevel(l));
            }
            Line::new().set(default.label()).size(11.0).show(ui);
        });
        hint(ui, default.about());
        if let Some(on) = judge_default {
            row_help(ui, "judge goalless", "Ask the supervisor to judge backlog and todo issues with no goal against the vision.", |ui| {
                let t = tap_toggle(ui, if on { "on" } else { "off" }, on);
                t.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, "judge goalless issues"));
                if t.clicked() {
                    action = Some(ProjectAction::JudgeDefault(!on));
                }
            });
        }
    });
    ui.add_space(8.0);
    field(ui, filter, "filter projects");
    ui.add_space(6.0);
    let needle = filter.trim().to_lowercase();
    for (p, trees) in rows {
        if !needle.is_empty()
            && !p.name.to_lowercase().contains(&needle)
            && !p.path.to_lowercase().contains(&needle)
        {
            continue;
        }
        section(ui, &p.name, &short_path(&p.path), |ui| {
            automation_rows(ui, p, default, deploying, &mut action);
            if let Some(global) = judge_default {
                judge_row(ui, p, global, &mut action);
            }
            ui.add_space(4.0);
            for w in trees {
                ui.horizontal(|ui| {
                    let tint = if w.missing { FAULT } else { VALUE };
                    Line::new().value(w.label()).tint(tint).size(11.5).show(ui);
                    if w.main {
                        chip(ui, "main", LEGEND, false);
                    }
                    if !w.node_name.is_empty() {
                        let down = lost.contains(&w.node_name);
                        let text = if down { format!("{} node lost", w.node_name) } else { w.node_name.clone() };
                        chip(ui, &text, if down { FAULT } else { TRACE }, down).widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Label, true, format!("worktree {} on node {text}", w.label()))
                        });
                    }
                    if w.missing {
                        chip(ui, "gone", FAULT, true);
                    }
                    if !w.main && !phone {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let label = if w.missing { "forget" } else { "remove" };
                            if ui.add(Key::new(label).outline(FAULT)).clicked() {
                                action = Some(ProjectAction::RemoveWorktree(w.clone()));
                            }
                        });
                    }
                });
                if !w.main && phone {
                    let label = if w.missing { "forget" } else { "remove" };
                    if ui.add(Key::new(label).outline(FAULT)).clicked() {
                        action = Some(ProjectAction::RemoveWorktree(w.clone()));
                    }
                }
            }
            if let Some((id, text)) = renaming.as_mut().filter(|(id, _)| *id == p.id) {
                let id = *id;
                let mut done = false;
                let mut save_clicked = false;
                let r = ui
                    .horizontal(|ui| {
                        let w = (ui.available_width() - 220.0).max(120.0);
                        let r = ui
                            .allocate_ui(Vec2::new(w, KEY_H), |ui| field(ui, text, "project name"));
                        let key = ui.add(Key::new("save name").solid(READOUT));
                        key.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, "save name")
                        });
                        save_clicked = key.clicked();
                        if ui.add(Key::new("cancel").outline(VALUE)).clicked() {
                            done = true;
                        }
                        r.inner
                    })
                    .inner;
                r.request_focus();
                let enter = r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (save_clicked || enter) && !text.trim().is_empty() {
                    action = Some(ProjectAction::Rename(id, text.trim().to_string()));
                    done = true;
                }
                if done {
                    *renaming = None;
                }
            }
            ui.horizontal_wrapped(|ui| {
                let rename = ui.add(Key::new("rename").outline(VALUE));
                rename.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, "rename project")
                });
                if rename.clicked() {
                    *renaming = Some((p.id, p.name.clone()));
                }
                if ui.add(Key::new("new worktree").outline(VALUE)).clicked() {
                    action = Some(ProjectAction::NewWorktree(p.id));
                }
                let vision = ui.add(Key::new("vision").outline(VALUE));
                vision.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, "project vision")
                });
                if vision.clicked() {
                    action = Some(ProjectAction::Vision(p.id));
                }
                if ui.add(Key::new("notes").outline(VALUE)).clicked() {
                    action = Some(ProjectAction::Notes(p.id));
                }
                if server_work && ui.add(Key::new("work").outline(VALUE)).clicked() {
                    action = Some(ProjectAction::Work(p.id));
                }
                if ui.add(Key::new("rescan").outline(VALUE)).clicked() {
                    action = Some(ProjectAction::Rescan(p.id));
                }
                if ui.add(Key::new("remove project").outline(FAULT)).clicked() {
                    action = Some(ProjectAction::Remove(p.id, p.name.clone()));
                }
            });
        });
        ui.add_space(8.0);
    }
    if rows.is_empty() {
        hint(ui, "no projects yet, add one from the chat list");
    }
    action
}
