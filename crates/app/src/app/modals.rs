//! The modal dialogs: scan, add project, file an issue, start a chat, add a worktree and confirm.

use super::*;

impl App {
    pub(super) fn modals(&mut self, ctx: &egui::Context) {
        self.add_project_modal(ctx);
        self.node_link_modal(ctx);
        self.add_workspace_modal(ctx);
        self.file_issue_modal(ctx);
        self.start_modal(ctx);
        self.worktree_modal(ctx);
        self.tags_modal(ctx);
        self.notes_modal(ctx);
        self.work_modal(ctx);
        self.vision_modal(ctx);
        self.confirm_modal(ctx);
        self.terminal_modal(ctx);
        self.settings_modal(ctx);
        self.onboarding_modal(ctx);
        self.scan_modal(ctx);
        self.help_modal(ctx);
        self.rename_chat_modal(ctx);
        self.rename_project_modal(ctx);
        self.viewer_modal(ctx);
    }

    /// The camera, looking for a pairing code. Pairs and closes itself when it reads one.
    pub(super) fn scan_modal(&mut self, ctx: &egui::Context) {
        let Some(scanner) = &self.scanner else {
            return;
        };
        let state = scanner.state();
        if let Scan::Found(text) = &state {
            let found = agentbench_core::pairing::Pairing::parse(text);
            self.scanner = None;
            self.scan_view = None;
            match found {
                Some(p) => self.pair(ctx, p),
                None => {
                    self.notice =
                        Some((false, "that code is not an agentbench pairing code".into()))
                }
            }
            return;
        }
        if let Some((grey, w, h)) = scanner.preview() {
            let (grey, w, h) = crate::scan::upright(&grey, w, h);
            let image = egui::ColorImage::from_gray([w, h], &grey);
            match &mut self.scan_view {
                Some(t) => t.set(image, egui::TextureOptions::LINEAR),
                None => {
                    self.scan_view =
                        Some(ctx.load_texture("scan", image, egui::TextureOptions::LINEAR))
                }
            }
        }
        let mut close = false;
        let view = self.scan_view.clone();
        let m = egui::Modal::new(egui::Id::unique("scan"))
            .backdrop_color(egui::Color32::from_black_alpha(200))
            .show(ctx, |ui| {
                ui.set_width(modal_width(ctx, 420.0));
                modal_title(ui, "Scan the code");
                match &state {
                    Scan::Failed(why) => status(ui, false, why),
                    Scan::Starting => hint(ui, "starting the camera"),
                    _ => hint(ui, "Point the camera at the code in agentbench's settings on your computer, under pair a phone."),
                }
                if let Some(t) = &view {
                    ui.add_space(8.0);
                    let width = ui.available_width();
                    let size = t.size_vec2();
                    ui.add(egui::Image::new(egui::load::SizedTexture::new(t.id(), size)).fit_to_exact_size(Vec2::new(width, width * size.y / size.x.max(1.0))));
                }
                ui.add_space(8.0);
                if ui.add(Key::new("cancel").outline(VALUE).min_width(100.0)).clicked() {
                    close = true;
                }
            });
        if m.should_close() || close {
            self.scanner = None;
            self.scan_view = None;
        } else {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    pub(super) fn terminal_modal(&mut self, ctx: &egui::Context) {
        let Some(t) = &mut self.terminal else {
            return;
        };
        let session = t.session;
        let now = web_time::Instant::now();
        let on_shell = t.job.is_none();
        let font = mono(13.0);
        let (cell_w, cell_h) = ctx.fonts_mut(|f| (f.glyph_width(&font, 'M'), f.row_height(&font)));
        let width = modal_width(ctx, 900.0);
        let height = (ctx.content_rect().height() * 0.6).clamp(200.0, 560.0);
        let size = (((height / cell_h) as u16).max(5), (((width - 20.0) / cell_w) as u16).max(20));
        if let Some(c) = &mut self.client {
            if t.jobs_asked.is_none_or(|a| now.duration_since(a) >= CONSOLE_EVERY) {
                c.jobs(session);
                t.jobs_asked = Some(now);
            }
            if on_shell {
                let data = terminal_bytes(&ctx.input(|i| i.events.clone()));
                let resize = if size != t.size { size } else { (0, 0) };
                if !data.is_empty() || resize != (0, 0) {
                    c.terminal_send(session, &data, resize.0, resize.1);
                    t.size = size;
                    t.asked = None;
                }
                if t.asked.is_none_or(|a| now.duration_since(a) >= TERMINAL_EVERY) {
                    c.terminal(session);
                    t.asked = Some(now);
                }
            }
        }
        let screen = t.screen.clone();
        let jobs = t.jobs.clone();
        let mut selected = t.job.clone();
        let mut close = false;
        let mut kill = None;
        let m = egui::Modal::new(egui::Id::unique("terminal"))
            .backdrop_color(egui::Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.horizontal(|ui| {
                    modal_title(ui, "Terminal");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        close = ui.add(Key::new("close").outline(FAULT)).clicked();
                    });
                });
                ui.horizontal_wrapped(|ui| {
                    if tab_chip(ui, "shell", READOUT, selected.is_none()).clicked() {
                        selected = None;
                    }
                    for j in &jobs {
                        let tint = if j.running {
                            OK
                        } else if j.exit == Some(0) {
                            LEGEND
                        } else {
                            FAULT
                        };
                        let on = selected.as_deref() == Some(j.handle.as_str());
                        if tab_chip(ui, &format!("{} {}", j.handle, job_state(j)), tint, on).clicked() {
                            selected = Some(j.handle.clone());
                        }
                    }
                });
                ui.add_space(4.0);
                let job = selected.as_ref().and_then(|h| jobs.iter().find(|j| &j.handle == h));
                let Some(job) = job else {
                    hint(
                        ui,
                        "A shell in this chat's folder. The agent never sees what you type or paste here. Commands the agent starts in the background get a tab each.",
                    );
                    ui.add_space(4.0);
                    egui::Frame::NONE.fill(CHASSIS).inner_margin(6).show(ui, |ui| {
                        ui.set_min_height(height);
                        let Some(s) = &screen else {
                            return hint(ui, "starting");
                        };
                        let origin = ui.cursor().min;
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(s.rows.join("\n")).font(font.clone()),
                            )
                            .wrap_mode(egui::TextWrapMode::Extend),
                        );
                        if s.cursor_shown && s.alive {
                            let at = origin
                                + Vec2::new(
                                    s.cursor_col as f32 * cell_w,
                                    s.cursor_row as f32 * cell_h,
                                );
                            ui.painter().rect_filled(
                                egui::Rect::from_min_size(at, Vec2::new(cell_w, cell_h)),
                                0.0,
                                READOUT.gamma_multiply(0.6),
                            );
                        }
                        if !s.alive {
                            hint(ui, "the shell has exited");
                        }
                    });
                    return;
                };
                note(ui, &job.command, LEGEND);
                ui.add_space(4.0);
                egui::Frame::NONE.fill(CHASSIS).inner_margin(6).show(ui, |ui| {
                    egui::ScrollArea::both()
                        .max_height(height)
                        .min_scrolled_height(height)
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            if job.dropped > 0 {
                                hint(
                                    ui,
                                    &format!("{} bytes of older output were dropped", job.dropped),
                                );
                            }
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(strip_ansi(&job.text)).font(font.clone()),
                                )
                                .selectable(true)
                                .wrap_mode(egui::TextWrapMode::Extend),
                            );
                        });
                });
                ui.add_space(6.0);
                footer(ui, |ui| {
                    if job.running
                        && ui.add(Key::new("stop it").solid(FAULT).min_width(100.0)).clicked()
                    {
                        kill = Some(job.handle.clone());
                    }
                });
            });
        if close || m.backdrop_response.clicked() {
            if let Some(c) = &mut self.client {
                c.terminal_close(session);
            }
            self.terminal = None;
            return;
        }
        if let Some(t) = &mut self.terminal {
            t.job = selected;
            if let Some(handle) = kill
                && let Some(c) = &mut self.client
            {
                c.kill_job(session, &handle);
                t.jobs_asked = None;
            }
        }
        ctx.request_repaint_after(TERMINAL_EVERY);
    }

    pub(super) fn add_project_modal(&mut self, ctx: &egui::Context) {
        if self.add_project.is_none() {
            return;
        }
        let (mut go, mut close) = (false, false);
        let servers: Vec<(u32, String)> =
            self.client.as_ref().filter(|h| h.multi()).map(|_| self.server_names()).unwrap_or_default();
        let Some(a) = &mut self.add_project else {
            return;
        };
        let m = egui::Modal::new(egui::Id::unique("add-project")).backdrop_color(egui::Color32::from_black_alpha(150)).show(ctx, |ui| {
            ui.set_width(modal_width(ctx, 500.0));
            modal_title(ui, "Add a project");
            section(ui, "repository", "a folder on the server", |ui| {
                if !servers.is_empty() {
                    row_help(ui, "server", "The machine the folder is on.", |ui| {
                        let current = servers
                            .iter()
                            .find(|(s, _)| *s == a.slot)
                            .map(|(_, n)| n.clone())
                            .unwrap_or_default();
                        egui::ComboBox::from_id_salt("add-project-server")
                            .selected_text(current)
                            .show_ui(ui, |ui| {
                                for (slot, name) in &servers {
                                    ui.selectable_value(&mut a.slot, *slot, name);
                                }
                            });
                    });
                }
                row_help(ui, "path", "Any folder inside the repo works, even a worktree. The main checkout becomes the project.", |ui| {
                    field(ui, &mut a.path, "~/git/snort");
                });
                row_help(ui, "name", "Taken from the origin remote when left empty.", |ui| {
                    field(ui, &mut a.name, "optional");
                });
                row_help(ui, "new folder", "Make the folder if it is missing and run git init in it, so a brand new project can start here.", |ui| {
                    ui.checkbox(&mut a.create, "create it");
                });
                row_help(ui, "plain folder", "No git: no worktrees or branches, sessions run in the folder itself. The tracker stays in the server database and nothing is ever written into the folder.", |ui| {
                    ui.checkbox(&mut a.folder, "plain folder, no git");
                });
            });
            if a.path.trim().is_empty() {
                note(ui, "Add is off: a folder path needed.", FAULT);
            }
            footer(ui, |ui| {
                if ui.add(Key::new(if a.create { "create" } else { "add" }).solid(READOUT).enabled(!a.path.trim().is_empty()).min_width(100.0)).clicked() {
                    go = true;
                }
                if ui.add(Key::new("cancel").outline(VALUE).min_width(100.0)).clicked() {
                    close = true;
                }
            });
        });
        if m.should_close() {
            close = true;
        }
        if go {
            let new = NewProject {
                path: a.path.trim().to_string(),
                name: Some(a.name.trim().to_string()).filter(|n| !n.is_empty()),
                create: a.create && !a.folder,
                folder: a.folder,
            };
            let slot = self.add_project.as_ref().map(|a| a.slot).unwrap_or(0);
            if let Some(c) = &mut self.client {
                c.add_project_on(slot, &new);
            }
            self.add_project = None;
        } else if close {
            self.add_project = None;
        }
    }

    pub(super) fn file_issue_modal(&mut self, ctx: &egui::Context) {
        let spaces = self.workspace_choices();
        let Some(mut form) = self.file_issue.take() else {
            return;
        };
        let f = &mut form;
        let model_level_known = self.server_has(f.project, agentbench_core::API_MODEL_LEVEL);
        let mut slot = crate::hub::slot_of(f.project);
        let name = self
            .overview
            .as_ref()
            .and_then(|o| o.projects.iter().find(|p| p.id == f.project))
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let (mut go, mut close) = (false, false);
        let m = egui::Modal::new(egui::Id::unique("file-issue"))
            .backdrop_color(egui::Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(modal_width(ctx, 520.0));
                modal_title(ui, &format!("File an issue in {name}"));
                section(ui, "issue", "what needs doing", |ui| {
                    if !spaces.is_empty() {
                        row(ui, "workspace", |ui| {
                            choice(ui, "issue-workspace", &mut slot, spaces.iter().cloned());
                        });
                    }
                    row(ui, "title", |ui| {
                        field(ui, &mut f.title, "fix the login loop");
                    });
                    prose(ui, &mut f.body, "details, steps, what done looks like", 6);
                    if model_level_known {
                        Line::new().legend("model level").size(10.0).show(ui);
                        if let Some(l) = super::widgets::level_picker(ui, f.level) {
                            f.level = l;
                        }
                    }
                });
                if f.title.trim().is_empty() {
                    note(ui, "File is off: a title needed.", FAULT);
                }
                footer(ui, |ui| {
                    if ui
                        .add(
                            Key::new("file")
                                .solid(READOUT)
                                .enabled(!f.title.trim().is_empty())
                                .min_width(100.0),
                        )
                        .clicked()
                    {
                        go = true;
                    }
                    if ui.add(Key::new("cancel").outline(VALUE).min_width(100.0)).clicked() {
                        close = true;
                    }
                });
            });
        if m.should_close() {
            close = true;
        }
        if slot != crate::hub::slot_of(form.project)
            && let Some(p) = self.first_project_of(slot)
        {
            form.project = p;
        }
        let f = &form;
        if go {
            let new = NewIssue {
                project_id: f.project,
                title: f.title.trim().to_string(),
                body: f.body.trim().to_string(),
                model_level: f.level,
                ..Default::default()
            };
            if let Some(c) = &mut self.client {
                c.add_issue(&new);
            }
        } else if !close {
            self.file_issue = Some(form);
        }
    }

    pub(super) fn start_modal(&mut self, ctx: &egui::Context) {
        let badges: HashMap<Id, String> = self
            .overview
            .iter()
            .flat_map(|o| &o.projects)
            .filter_map(|p| Some((p.id, self.server_label(p.id)?)))
            .collect();
        let Some(o) = &self.overview else {
            return;
        };
        let issue = self.start.as_ref().and_then(|s| s.issue).and_then(|id| self.issues_tagged().into_iter().find(|i| i.id == id));
        let Some(s) = &mut self.start else {
            return;
        };
        let agents = o.agents.clone();
        let agent_models = self.agent_models.clone();
        let trees: Vec<Worktree> = o
            .worktrees
            .iter()
            .filter(|w| w.project_id == s.project && !w.missing)
            .cloned()
            .collect();
        let projects: Vec<(Id, String)> = o
            .projects
            .iter()
            .map(|p| {
                (
                    p.id,
                    if p.supervisor {
                        "supervisor".to_string()
                    } else if p.home {
                        "~ (no repo)".to_string()
                    } else {
                        format!("{}{}", p.name, badges.get(&p.id).map(|n| format!(" [{n}]")).unwrap_or_default())
                    },
                )
            })
            .collect();
        let project = o
            .projects
            .iter()
            .find(|p| p.id == s.project)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let (mut go, mut close) = (false, false);
        let m = egui::Modal::new(egui::Id::unique("start")).backdrop_color(egui::Color32::from_black_alpha(150)).show(ctx, |ui| {
            ui.set_width(modal_width(ctx, 520.0));
            modal_title(ui, &match &issue {
                Some(i) => format!("Start an agent on #{}", crate::hub::untag(i.id)),
                None => format!("Start an agent in {project}"),
            });
            if issue.is_none() {
                section(ui, "project", "where it works", |ui| {
                    row(ui, "project", |ui| {
                        let before = s.project;
                        choice(ui, "start-project", &mut s.project, projects.iter().cloned());
                        if s.project != before {
                            s.place = PlaceChoice::Main;
                            s.branch.clear();
                        }
                    });
                });
                ui.add_space(8.0);
            }
            section(ui, "agent", "who does the work", |ui| {
                row(ui, "agent", |ui| {
                    if choice(ui, "agent", &mut s.agent, agents.iter().map(|a| {
                        let label = if a.available { a.label.clone() } else { format!("{} (not installed)", a.label) };
                        (a.name.clone(), label)
                    })) {
                        s.model.clear();
                    }
                });
                row_help(ui, "model", "Passed to the agent as is. Empty uses its default.", |ui| {
                    let list = agent_models.get(&s.agent);
                    model_input(ui, "start-model", &mut s.model, "default", list);
                });
            });
            ui.add_space(8.0);
            section(ui, "worktree", "where it works", |ui| {
                let mut opts: Vec<(PlaceChoice, String)> = vec![(PlaceChoice::New, "a new worktree".into())];
                for w in &trees {
                    let label = if w.main { format!("{} (main checkout)", w.label()) } else { w.label() };
                    opts.push((if w.main { PlaceChoice::Main } else { PlaceChoice::Existing(w.id) }, label));
                }
                row(ui, "place", |ui| {
                    choice(ui, "place", &mut s.place, opts);
                });
                if s.place == PlaceChoice::New {
                    row_help(ui, "branch", "Made off the main checkout's branch, beside the repo in .worktrees.", |ui| {
                        let hint_text = issue.as_ref().map(|i| format!("issue-{}-{}", crate::hub::untag(i.id), agentbench_core::branch_slug(&i.title))).unwrap_or("fix-login".into());
                        field(ui, &mut s.branch, &hint_text);
                    });
                }
                let busy = trees.iter().any(|w| {
                    let here = match &s.place {
                        PlaceChoice::Main => w.main,
                        PlaceChoice::Existing(id) => w.id == *id,
                        PlaceChoice::New => false,
                    };
                    here && o.sessions.iter().any(|x| x.worktree_id == w.id && x.status.busy())
                });
                if busy {
                    note(ui, "Another agent is working in this worktree. Two agents in one checkout will trip over each other.", WARN);
                }
            });
            ui.add_space(8.0);
            section(ui, "prompt", if issue.is_some() { "empty sends the issue" } else { "the first message" }, |ui| {
                prose(ui, &mut s.prompt, "what should it do", 4);
            });
            let available = agents.iter().any(|a| a.name == s.agent && a.available);
            let needs_branch = s.place == PlaceChoice::New && s.branch.trim().is_empty() && issue.is_none();
            if !available {
                status(ui, false, "that agent is not installed on the server");
            } else if needs_branch {
                status(ui, false, "name the branch for the new worktree");
            }
            footer(ui, |ui| {
                let ready = available && !needs_branch;
                if ui.add(Key::new("start").solid(READOUT).enabled(ready).min_width(100.0)).clicked() {
                    go = true;
                }
                if ui.add(Key::new("cancel").outline(VALUE).min_width(100.0)).clicked() {
                    close = true;
                }
            });
        });
        if m.should_close() {
            close = true;
        }
        if go {
            let place = match &s.place {
                PlaceChoice::Main => Place::Main,
                PlaceChoice::Existing(id) => Place::Existing { worktree_id: *id },
                PlaceChoice::New => Place::New { branch: s.branch.trim().to_string() },
            };
            let new = NewSession {
                parent: None,
                project_id: s.project,
                agent: s.agent.clone(),
                place,
                title: None,
                model: Some(s.model.trim().to_string()).filter(|m| !m.is_empty()),
                issue_id: s.issue,
                prompt: Some(s.prompt.trim().to_string()).filter(|p| !p.is_empty()),
                attachments: Vec::new(),
            };
            if let Some(c) = &mut self.client {
                match s.issue {
                    Some(iid) => c.start_issue(iid, &new),
                    None => c.add_session(&new),
                }
                self.awaiting.push((new.project_id, s.issue, Instant::now()));
            }
            self.start = None;
        } else if close {
            self.start = None;
        }
    }

    pub(super) fn worktree_modal(&mut self, ctx: &egui::Context) {
        let Some((pid, branch)) = &mut self.new_worktree else {
            return;
        };
        let (mut go, mut close) = (false, false);
        let m = egui::Modal::new(egui::Id::unique("worktree")).backdrop_color(egui::Color32::from_black_alpha(150)).show(ctx, |ui| {
            ui.set_width(modal_width(ctx, 460.0));
            modal_title(ui, "New worktree");
            section(ui, "branch", "checked out beside the repo", |ui| {
                row_help(ui, "name", "An existing branch is checked out, a new one is made off the main checkout.", |ui| {
                    field(ui, branch, "fix-login");
                });
            });
            if branch.trim().is_empty() {
                note(ui, "Make it is off: a branch name needed.", FAULT);
            }
            footer(ui, |ui| {
                if ui.add(Key::new("make it").solid(READOUT).enabled(!branch.trim().is_empty()).min_width(100.0)).clicked() {
                    go = true;
                }
                if ui.add(Key::new("cancel").outline(VALUE).min_width(100.0)).clicked() {
                    close = true;
                }
            });
        });
        if m.should_close() {
            close = true;
        }
        if go {
            let (pid, branch) = (*pid, branch.trim().to_string());
            if let Some(c) = &mut self.client {
                c.add_worktree(pid, &NewWorktree { branch, base: None });
            }
            self.new_worktree = None;
        } else if close {
            self.new_worktree = None;
        }
    }

    pub(super) fn rename_chat_modal(&mut self, ctx: &egui::Context) {
        let Some((sid, text)) = &mut self.rename_chat else {
            return;
        };
        let (mut go, mut close) = (false, false);
        let m = egui::Modal::new(egui::Id::unique("rename-chat"))
            .backdrop_color(egui::Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(modal_width(ctx, 460.0));
                modal_title(ui, "Rename chat");
                section(ui, "title", "the name shown in the chat list", |ui| {
                    let r = field(ui, text, "chat title");
                    r.request_focus();
                    go |= r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                });
                if text.trim().is_empty() {
                    note(ui, "Rename is off: a title needed.", FAULT);
                }
                footer(ui, |ui| {
                    let ready = !text.trim().is_empty();
                    if ui
                        .add(Key::new("rename").solid(READOUT).enabled(ready).min_width(100.0))
                        .clicked()
                    {
                        go = true;
                    }
                    if ui.add(Key::new("cancel").outline(VALUE).min_width(100.0)).clicked() {
                        close = true;
                    }
                });
            });
        if m.should_close() {
            close = true;
        }
        if go && !text.trim().is_empty() {
            let (sid, title) = (*sid, text.trim().to_string());
            if let Some(c) = &mut self.client {
                c.rename_session(sid, &title);
            }
            self.rename_chat = None;
        } else if close {
            self.rename_chat = None;
        }
    }

    pub(super) fn rename_project_modal(&mut self, ctx: &egui::Context) {
        let Some((pid, text)) = &mut self.rename_project else {
            return;
        };
        let (mut go, mut close) = (false, false);
        let m = egui::Modal::new(egui::Id::unique("rename-project"))
            .backdrop_color(egui::Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(modal_width(ctx, 460.0));
                modal_title(ui, "Rename project");
                section(ui, "name", "the name shown in the project list", |ui| {
                    let r = field(ui, text, "project name");
                    r.request_focus();
                    go |= r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                });
                if text.trim().is_empty() {
                    note(ui, "Save name is off: a name needed.", FAULT);
                }
                footer(ui, |ui| {
                    let ready = !text.trim().is_empty();
                    let key = ui.add(Key::new("save name").solid(READOUT).enabled(ready).min_width(100.0));
                    key.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "save name"));
                    if key.clicked() {
                        go = true;
                    }
                    if ui.add(Key::new("cancel").outline(VALUE).min_width(100.0)).clicked() {
                        close = true;
                    }
                });
            });
        if m.should_close() {
            close = true;
        }
        if go && !text.trim().is_empty() {
            let (pid, name) = (*pid, text.trim().to_string());
            if let Some(c) = &mut self.client {
                c.update_project(pid, &agentbench_core::ProjectPatch { name: Some(name), ..Default::default() });
            }
            self.rename_project = None;
        } else if close {
            self.rename_project = None;
        }
    }

    pub(super) fn help_modal(&mut self, ctx: &egui::Context) {
        if !self.help {
            return;
        }
        let mut close = false;
        let m = egui::Modal::new(egui::Id::unique("help"))
            .backdrop_color(egui::Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(modal_width(ctx, 520.0));
                modal_title(ui, "Help");
                section(ui, "keys", "press F1 to open or close this", |ui| {
                    for (keys, what) in SHORTCUTS {
                        ui.horizontal(|ui| {
                            ui.allocate_ui_with_layout(
                                Vec2::new(130.0, 18.0),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.set_min_width(130.0);
                                    ui.label(
                                        egui::RichText::new(keys)
                                            .monospace()
                                            .size(11.5)
                                            .color(READOUT),
                                    );
                                },
                            );
                            ui.add(egui::Label::new(egui::RichText::new(what).size(11.5).color(VALUE)).wrap());
                        });
                    }
                });
                ui.add_space(8.0);
                section(ui, "the chat list", "on the left", |ui| {
                    for line in LIST_HELP {
                        note(ui, line, LEGEND);
                    }
                });
                ui.add_space(8.0);
                note(
                    ui,
                    format!("agentbench {} (api {})", env!("CARGO_PKG_VERSION"), agentbench_core::API_VERSION),
                    LEGEND,
                );
                footer(ui, |ui| {
                    close = ui.add(Key::new("close").outline(VALUE).min_width(100.0)).clicked();
                });
            });
        if close || m.should_close() {
            self.help = false;
        }
    }

    pub(super) fn notes_modal(&mut self, ctx: &egui::Context) {
        let Some((pid, notes)) = &self.notes_view else {
            return;
        };
        let pid = *pid;
        let (mut close, mut restore, mut compact) = (false, None, false);
        let can_compact = self.server_has(pid, agentbench_core::API_MEMORY_COMPACT);
        let m = egui::Modal::new(egui::Id::unique("notes"))
            .backdrop_color(egui::Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(modal_width(ctx, 560.0));
                modal_title(ui, "Project notes");
                if notes.is_empty() {
                    note(ui, "No notes yet.", LEGEND);
                }
                egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                    for n in notes {
                        section(ui, &n.topic, "every version, newest first", |ui| {
                            for v in &n.versions {
                                let live = n.current.as_deref() == Some(v.body.as_str());
                                let who = match &v.session {
                                    Some(s) => format!("{} ({s})", v.author),
                                    None => v.author.clone(),
                                };
                                let tag = if live { " (current)" } else { "" };
                                note(ui, format!("{who}{tag}: {}", v.body), LEGEND);
                                if !live
                                    && ui
                                        .add(Key::new(format!("restore {}", v.id)).outline(VALUE))
                                        .clicked()
                                {
                                    restore = Some(v.id);
                                }
                            }
                        });
                    }
                });
                footer(ui, |ui| {
                    if ui.add(Key::new("close").outline(VALUE).min_width(100.0)).clicked() {
                        close = true;
                    }
                    if can_compact && ui.add(Key::new("compact").outline(VALUE).min_width(100.0)).clicked() {
                        compact = true;
                    }
                });
            });
        if compact && let Some(c) = &mut self.client {
            c.compact_notes(pid);
        }
        if let Some(v) = restore
            && let Some(c) = &mut self.client
        {
            c.restore_note(pid, v);
        }
        if close || m.should_close() {
            self.notes_view = None;
        }
    }

    pub(super) fn vision_modal(&mut self, ctx: &egui::Context) {
        let name = self
            .vision_edit
            .as_ref()
            .and_then(|e| {
                self.overview.as_ref()?.projects.iter().find(|p| p.id == e.project).map(|p| p.name.clone())
            })
            .unwrap_or_default();
        let Some(e) = &mut self.vision_edit else {
            return;
        };
        let (mut save, mut close, mut restore) = (false, false, None);
        let m = egui::Modal::new(egui::Id::unique("vision"))
            .backdrop_color(egui::Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(modal_width(ctx, 600.0));
                modal_title(ui, &format!("Vision for {name}"));
                egui::ScrollArea::vertical().max_height(480.0).show(ui, |ui| {
                    section(ui, "summary", "what the project is for", |ui| {
                        prose(ui, &mut e.summary, "vision summary", 3);
                    });
                    section(ui, "goals", "in order; work is judged against the active ones", |ui| {
                        let mut drop = None;
                        for (n, g) in e.goals.iter_mut().enumerate() {
                            ui.horizontal(|ui| {
                                let id = if g.id.is_empty() { "new".to_string() } else { g.id.clone() };
                                Line::new().value(id).tint(LEGEND).size(11.0).show(ui);
                                ui.allocate_ui(Vec2::new(110.0, KEY_H), |ui| {
                                    choice(
                                        ui,
                                        ("goal status", n),
                                        &mut g.status,
                                        [
                                            agentbench_core::GoalStatus::Active,
                                            agentbench_core::GoalStatus::Done,
                                            agentbench_core::GoalStatus::Dropped,
                                        ]
                                        .map(|s| (s, s.as_str().to_string())),
                                    );
                                });
                                if ui.add(Key::new("drop").id_salt(("drop goal", n)).outline(FAULT)).clicked() {
                                    drop = Some(n);
                                }
                            });
                            field(ui, &mut g.text, "goal text");
                        }
                        if let Some(n) = drop {
                            e.goals.remove(n);
                        }
                        let add = ui.add(Key::new("add goal").outline(VALUE));
                        add.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "add goal"));
                        if add.clicked() {
                            e.goals.push(agentbench_core::Goal::default());
                        }
                    });
                    section(ui, "non-goals", "one per line", |ui| {
                        prose(ui, &mut e.non_goals, "non-goals", 3);
                    });
                    section(ui, "history", "every version, newest first", |ui| {
                        if e.versions.is_empty() {
                            note(ui, "No versions yet.", LEGEND);
                        }
                        for (n, v) in e.versions.iter().enumerate() {
                            let tag = if n == 0 { " (current)" } else { "" };
                            note(ui, format!("{}{tag}: {}", v.author, v.body.summary), LEGEND);
                            if n > 0
                                && ui.add(Key::new(format!("restore {}", v.id)).outline(VALUE)).clicked()
                            {
                                restore = Some(v.id);
                            }
                        }
                    });
                });
                footer(ui, |ui| {
                    let key = ui.add(Key::new("save vision").solid(READOUT).min_width(100.0));
                    key.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "save vision"));
                    if key.clicked() {
                        save = true;
                    }
                    if ui.add(Key::new("cancel").outline(VALUE).min_width(100.0)).clicked() {
                        close = true;
                    }
                });
            });
        if m.should_close() {
            close = true;
        }
        let project = e.project;
        if save {
            let body = e.body();
            if let Some(c) = &mut self.client {
                c.put_vision(project, &body);
            }
            self.vision_edit = None;
        } else if let Some(v) = restore {
            if let Some(c) = &mut self.client {
                c.restore_vision(project, v);
            }
            self.vision_edit = None;
        } else if close {
            self.vision_edit = None;
        }
    }

    pub(super) fn tags_modal(&mut self, ctx: &egui::Context) {
        let Some((pid, text)) = &mut self.edit_tags else {
            return;
        };
        let (mut go, mut close) = (false, false);
        let m = egui::Modal::new(egui::Id::unique("tags"))
            .backdrop_color(egui::Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(modal_width(ctx, 460.0));
                modal_title(ui, "Project groups");
                section(ui, "groups", "separate with commas", |ui| {
                    row_help(
                        ui,
                        "names",
                        "Used to filter the project list and the all projects board.",
                        |ui| {
                            field(ui, text, "infra, games");
                        },
                    );
                });
                footer(ui, |ui| {
                    if ui.add(Key::new("save").solid(READOUT).min_width(100.0)).clicked() {
                        go = true;
                    }
                    if ui.add(Key::new("cancel").outline(VALUE).min_width(100.0)).clicked() {
                        close = true;
                    }
                });
            });
        if m.should_close() {
            close = true;
        }
        if go {
            let tags = text.split(',').map(str::to_string).collect();
            let pid = *pid;
            if let Some(c) = &mut self.client {
                c.update_project(pid, &ProjectPatch { tags: Some(tags), ..Default::default() });
            }
            self.edit_tags = None;
        } else if close {
            self.edit_tags = None;
        }
    }

    pub(super) fn confirm_modal(&mut self, ctx: &egui::Context) {
        self.headphones_modal(ctx);
        let Some(c) = &self.confirm else {
            return;
        };
        let (title, body, key) = match c {
            Confirm::Session(_, name) => (
                format!("Close {name}?"),
                "The agent is stopped if it is working and the conversation is deleted. When it is the last chat in its worktree and nothing is uncommitted, the worktree is removed too, and its branch if merged.",
                "close and delete",
            ),
            Confirm::Issue(_, name) => (
                format!("Delete {name}?"),
                "Its comments go with it. Sessions that worked on it are kept.",
                "delete",
            ),
            Confirm::Merge(_, n, name) => (
                format!("Merge pull request #{n}, {name}?"),
                "GitHub merges it with the project's merge method. The server checks first that the checks pass and that you approved its review; branch protection still applies.",
                "merge",
            ),
            Confirm::Node(_, name) => (
                format!("Forget {name}?"),
                "The node and its leftover worktree rows are removed from this server. Pair it again to bring it back.",
                "forget",
            ),
            Confirm::Rewind(_, _, _, edit) => (
                "Rewind to here?".to_string(),
                if *edit {
                    "The agent carries on from this message with your new text. Everything after it leaves what the model sees but stays in the transcript. Edits and commands after this point were not undone."
                } else {
                    "The agent carries on from this message. Everything after it leaves what the model sees but stays in the transcript. Edits and commands after this point were not undone."
                },
                "rewind",
            ),
        };
        let mut done = false;
        let mut gone = None;
        let m = egui::Modal::new(egui::Id::unique("confirm"))
            .backdrop_color(egui::Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(modal_width(ctx, 400.0));
                modal_title(ui, &title);
                note(ui, body, LEGEND);
                footer(ui, |ui| {
                    let tint = if matches!(c, Confirm::Merge(..)) { READOUT } else { FAULT };
                    if ui.add(Key::new(key).solid(tint).min_width(100.0)).clicked() {
                        if let Some(client) = &mut self.client {
                            match c {
                                Confirm::Session(id, _) => {
                                    client.delete_session(*id);
                                    gone = Some(*id);
                                }
                                Confirm::Issue(id, _) => client.delete_issue(*id),
                                Confirm::Merge(pid, n, _) => client.pull_merge(*pid, *n),
                                Confirm::Node(id, _) => client.forget_node(*id),
                                Confirm::Rewind(session, at, text, edit) => {
                                    client.rewind(*session, *at, edit.then_some(text.as_str()));
                                }
                            }
                        }
                        done = true;
                    }
                    if ui.add(Key::new("keep it").outline(VALUE).min_width(100.0)).clicked() {
                        done = true;
                    }
                });
            });
        if let Some(id) = gone {
            self.forget(id);
        }
        if done || m.should_close() {
            self.confirm = None;
        }
    }

    fn headphones_modal(&mut self, ctx: &egui::Context) {
        if !self.asking_headphones() {
            return;
        }
        let mut answer = None;
        let m = egui::Modal::new(egui::Id::unique("headphones"))
            .backdrop_color(egui::Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(modal_width(ctx, 400.0));
                modal_title(ui, "Are you on headphones?");
                note(
                    ui,
                    "Hands free keeps the microphone open while replies are read aloud. Through speakers the reply would feed back into the microphone. This machine cannot tell what the sound plays through, so it asks once and remembers.",
                    LEGEND,
                );
                footer(ui, |ui| {
                    if ui.add(Key::new("headphones").solid(OK).min_width(100.0)).clicked() {
                        answer = Some(true);
                    }
                    if ui.add(Key::new("speakers").outline(VALUE).min_width(100.0)).clicked() {
                        answer = Some(false);
                    }
                });
            });
        if let Some(a) = answer {
            self.answer_headphones(a);
        } else if m.should_close() {
            self.dismiss_headphones();
        }
    }

    /// Escape stops the agent working in the open chat. Dialogs, pickers and menus take the
    /// key first to close themselves, so this only sees an Escape nothing else wanted.
    pub(super) fn escape_stops_agent(&mut self, ctx: &egui::Context) {
        // Escape while the microphone is open throws the take away, and only that.
        if egui::Popup::is_any_open(ctx) || (self.voice.listening() && !self.voice.open()) {
            return;
        }
        let Some(s) = self.current_session().filter(|s| s.status.busy()).map(|s| s.id) else {
            return;
        };
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            && let Some(c) = &mut self.client
        {
            c.interrupt(s);
        }
    }
}

const SHORTCUTS: [(&str, &str); 12] = [
    ("F1", "this help"),
    ("Ctrl+N", "new chat: pick the project, agent, model and worktree"),
    ("Enter", "send the message"),
    ("Shift+Enter", "a new line in the message"),
    ("Up / Down", "step through the messages you sent in this chat"),
    ("Esc", "stop the agent working in the open chat"),
    ("Ctrl+M", "speak instead of typing"),
    ("T", "cycle the chat view: everything, text and tools, text only"),
    ("Ctrl+F", "search this chat; Enter and Shift+Enter step through the matches"),
    ("Ctrl+V", "paste text or a picture into the message"),
    ("Ctrl+C", "clear the draft when no text is selected"),
    ("Esc in a dialog", "close it"),
];

const LIST_HELP: [&str; 4] = [
    "Chats are listed in the order they were started, newest first.",
    "Click one to open it. In a grid it fills the focused tile.",
    "Right click a chat to stop it or close it.",
    "Projects and worktrees are managed in Settings, on the projects page.",
];
