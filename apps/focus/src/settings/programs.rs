//! Responsibility: Draw the Settings tab's program installs and uninstalls (`system_care`'s
//! installer, uninstall, visible and relayed runs): the list of installed programs with its
//! uninstall question, "설치 파일로 설치하기", and the visible and relayed runs waiting or done.
//! The relayed run's questions have a window of their own (`crate::relay_window`).

use super::*;

/// "멈추기": stop the installer or uninstaller the service runs now. What it did, when pressed.
fn stop_button(ui: &mut egui::Ui, session: u32) -> Option<String> {
    ui.small_button("멈추기")
        .on_hover_text(
            "30초쯤 안에 이 설치·지우기를 멈춥니다. 하던 일이 반쯤 된 채로 남을 수 있습니다.",
        )
        .clicked()
        .then(|| match call_value(session, "program_stop", json!({})) {
            Ok(_) => "멈추는 중입니다. 30초쯤 걸릴 수 있습니다.".into(),
            Err(error) => error,
        })
}

/// What the service could not finish because it was stopped itself, until the next program
/// starts.
pub(super) fn interrupted_ui(ui: &mut egui::Ui, care: &CareStatus) {
    if let Some(interrupted) = &care.state.interrupted {
        ui.colored_label(
            YELLOW,
            format!(
                "서비스가 꺼져서 끝나지 못했습니다(이 프로그램의 업데이트나 PC 다시 시작): {}. 필요하면 \
                 다시 눌러 주세요. ({}에 알게 됨)",
                interrupted.what.join(", "),
                local(interrupted.noticed_at)
            ),
        );
    }
}

impl SettingsTab {
    /// "설치된 프로그램에서 고르기": the programs the service sees through winget and in Windows'
    /// own list, each with a button that puts its winget id on the update list (saved with the
    /// section's 적용; not for a program winget does not know) and one that asks the service to
    /// uninstall it (`system_care::uninstall`, `system_care::visible`).
    pub(super) fn installed_picker_ui(
        &mut self,
        ui: &mut egui::Ui,
        care: &CareStatus,
        protected: bool,
    ) {
        egui::CollapsingHeader::new("설치된 프로그램에서 고르기")
            .id_salt("installed_programs")
            .show(ui, |ui| {
                ui.small(
                    "서비스가 이 PC의 모든 계정에 설치된 프로그램을 읽어 옵니다. winget에 없는 \
                     프로그램은 업데이트할 수 없고 지우기만 됩니다. \"넣기\"를 누르면 위 목록에 들어가고, 아래의 \"적용\"을 눌러야 \
                     저장됩니다. \"지우기\"를 누르면 한 번 더 묻고, 서비스가 관리자 권한으로 그 \
                     프로그램을 모든 계정에서 지웁니다. 창 없이 지우기는 엄격 모드에서도 바로 되고, \
                     창을 보여 주고 지우기는 엄격 모드에서 확인을 받아야 합니다. 이 프로그램과 \
                     winget은 지울 수 없습니다. 한 사용자 계정에만 설치된 프로그램과 Microsoft Store에서 받은 앱은 \
                     서비스에게 보이지 않아 여기에 나오지 않습니다. Store 앱은 Store가 저절로 \
                     업데이트합니다.",
                );
                let listed = care.installed.as_ref();
                ui.horizontal(|ui| {
                    let label = if listed.is_some() {
                        "다시 읽기"
                    } else {
                        "목록 읽기"
                    };
                    if ui
                        .add_enabled(!care.installed_waiting, egui::Button::new(label))
                        .clicked()
                    {
                        if let Err(error) =
                            call_value(self.session, "installed_programs_refresh", json!({}))
                        {
                            self.care_message = error;
                        }
                        self.care_fetched_at = None;
                    }
                    if care.installed_waiting {
                        ui.spinner();
                        ui.small("서비스가 목록을 읽는 중입니다. 1분쯤 걸릴 수 있습니다.");
                    } else if let Some(listed_at) = listed.and_then(|list| list.listed_at) {
                        ui.small(format!("읽은 때: {}", local(listed_at)));
                    }
                });
                let Some(list) = listed else {
                    return;
                };
                if !list.error.is_empty() {
                    ui.colored_label(RED, format!("목록을 읽지 못했습니다: {}", list.error));
                }
                if list.programs.is_empty() {
                    if list.error.is_empty() {
                        ui.small("설치된 프로그램이 없습니다.");
                    }
                    return;
                }
                ui.horizontal(|ui| {
                    ui.label("찾기:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.installed_filter)
                            .hint_text("이름, ID, 만든 회사의 일부")
                            .desired_width(200.0),
                    );
                });
                let filter = self.installed_filter.trim().to_lowercase();
                let Some(drafts) = &mut self.drafts else {
                    return;
                };
                let chosen = &mut drafts.ai_focus.updatable_programs;
                let waiting: Vec<String> = care
                    .pending_uninstalls
                    .iter()
                    .map(|request| request.program.to_lowercase())
                    .collect();
                let uninstall_confirm = &mut self.uninstall_confirm;
                let shown: Vec<&system_care::InstalledProgram> = list
                    .programs
                    .iter()
                    .filter(|program| {
                                    filter.is_empty()
                                        || program.name.to_lowercase().contains(&filter)
                                        || program.id.to_lowercase().contains(&filter)
                                        || program.publisher.to_lowercase().contains(&filter)
                                })
                    .collect();
                if shown.is_empty() {
                    ui.small(format!(
                        "\"{}\"이(가) 들어간 프로그램이 없습니다. 방금 설치했거나 지웠으면 \"다시 \
                         읽기\"를 누르세요.",
                        self.installed_filter.trim()
                    ));
                }
                egui::ScrollArea::vertical()
                    .id_salt("installed_programs_scroll")
                    // Inside the tab's own scroll area the list would shrink to a few rows.
                    .min_scrolled_height(280.0)
                    .max_height(280.0)
                    .show(ui, |ui| {
                        egui::Grid::new("installed_programs_grid")
                            .striped(true)
                            .num_columns(3)
                            .show(ui, |ui| {
                                ui.strong("이름과 ID");
                                ui.strong("버전");
                                ui.label("");
                                ui.end_row();
                                for program in &shown {
                                    let in_winget = !system_care::is_windows_id(&program.id);
                                    let below_the_name = if in_winget {
                                        egui::RichText::new(&program.id).monospace()
                                    } else {
                                        let made_by = match program.publisher.as_str() {
                                            "" => "만든 회사 모름",
                                            publisher => publisher,
                                        };
                                        egui::RichText::new(format!("winget에 없음 · {made_by}"))
                                    };
                                    ui.vertical(|ui| {
                                        ui.set_min_width(240.0);
                                        ui.add(egui::Label::new(&program.name).truncate());
                                        ui.add(
                                            egui::Label::new(below_the_name.small()).truncate(),
                                        );
                                    });
                                    if program.available.is_empty() {
                                        ui.label(&program.version);
                                    } else {
                                        ui.colored_label(
                                            YELLOW,
                                            format!("{} → {}", program.version, program.available),
                                        )
                                        .on_hover_text("winget에 새 버전이 있습니다");
                                    }
                                    ui.horizontal(|ui| {
                                        let already = chosen
                                            .iter()
                                            .any(|listed| listed.eq_ignore_ascii_case(&program.id));
                                        if !in_winget {
                                            ui.add_enabled(false, egui::Button::new("넣기").small())
                                                .on_disabled_hover_text(
                                                    "winget에 없는 프로그램은 업데이트할 수 없습니다",
                                                );
                                        } else if already {
                                            ui.add_enabled(
                                                false,
                                                egui::Button::new("목록에 있음").small(),
                                            );
                                        } else if ui.small_button("넣기").clicked() {
                                            chosen.insert(program.id.clone());
                                        }
                                        let protected =
                                            system_care::uninstall::is_protected(&program.id);
                                        let pending = waiting.contains(&program.id.to_lowercase());
                                        let remove = ui
                                            .add_enabled(
                                                !protected && !pending,
                                                egui::Button::new(if pending {
                                                    "지우는 중"
                                                } else {
                                                    "지우기"
                                                })
                                                .small(),
                                            )
                                            .on_disabled_hover_text(if protected {
                                                "이 프로그램과 winget은 지울 수 없습니다"
                                            } else {
                                                "삭제를 기다리고 있습니다"
                                            });
                                        if remove.clicked() {
                                            *uninstall_confirm =
                                                Some((program.id.clone(), program.name.clone()));
                                        }
                                    });
                                    ui.end_row();
                                }
                            });
                    });
                self.uninstall_ui(ui, care, protected);
            });
    }

    /// The question before an uninstall ("지우기" on the list of installed programs), and the
    /// uninstalls waiting, running and done.
    pub(super) fn uninstall_ui(&mut self, ui: &mut egui::Ui, care: &CareStatus, protected: bool) {
        if let Some((program, name)) = self.uninstall_confirm.clone() {
            let in_winget = !system_care::is_windows_id(&program);
            ui.group(|ui| {
                ui.colored_label(
                    RED,
                    if in_winget {
                        format!("\"{name}\"({program})을(를) 이 PC에서 지울까요?")
                    } else {
                        format!("\"{name}\"을(를) 이 PC에서 지울까요?")
                    },
                );
                ui.small(
                    "모든 계정에서 지워지고 되돌릴 수 없습니다. 업데이트 목록에 있으면 목록에서도 \
                     빼서, 하루 한 번 업데이트가 다시 설치하지 않게 합니다.",
                );
                ui.small(if in_winget {
                    "창 없이 지우기: 서비스가 관리자 권한으로, 화면 없이 지웁니다. 지우는 프로그램이 \
                     무언가를 물으면 답할 수 없어서 5분 뒤에(길면 30분) 멈추고 실패합니다. Clip Studio \
                     Paint가 그렇습니다. 끝난 뒤에 정말 지워졌는지 다시 확인합니다."
                } else {
                    "창 없이 지우기는 winget으로 하므로, winget에 없는 이 프로그램에는 쓸 수 없습니다."
                });
                ui.small(
                    "대신 눌러 주며 지우기: 서비스가 지우는 프로그램을 보이지 않는 화면에서 띄우고, \
                     그 창의 글자와 단추를 따로 뜨는 \"대신 눌러 주기\" 창에 옮겨 보여 줍니다. 고른 \
                     단추는 서비스가 대신 \
                     누릅니다. 엄격 모드에서도 바로 됩니다.",
                );
                ui.small(if protected {
                    "창을 보여 주고 지우기: 지우는 프로그램의 창이 이 화면에 뜨고 직접 누릅니다. \
                     그 창은 관리자 권한을 가지므로, 엄격 모드에서는 예약된 업데이트가 되어 확인 \
                     질문에 정해진 횟수만큼 \"예\"라고 답해야 실행됩니다."
                } else {
                    "창을 보여 주고 지우기: 지우는 프로그램의 창이 이 화면에 뜨고 직접 누릅니다. \
                     지금은 엄격 모드가 아니므로 몇 초 뒤에 뜹니다."
                });
                ui.horizontal(|ui| {
                    if ui
                        .add(crate::style::primary("대신 눌러 주며 지우기(추천)", true))
                        .clicked() {
                        self.uninstall_message = self.request_visible(
                            json!({ "action": "uninstall", "program": program, "mode": "relayed" }),
                            &format!("\"{name}\" 지우기"),
                        );
                        self.uninstall_confirm = None;
                    }
                    if in_winget && ui.button("창 없이 지우기").clicked() {
                        self.uninstall_message = match call_value(
                            self.session,
                            "uninstall_program",
                            json!({ "program": program }),
                        ) {
                            Ok(_) => format!(
                                "서비스에 \"{name}\" 지우기를 맡겼습니다. 몇 초 뒤에 시작됩니다."
                            ),
                            Err(error) => error,
                        };
                        // The list shown here follows: no "넣기" left for it.
                        if let Some(drafts) = &mut self.drafts {
                            drafts
                                .ai_focus
                                .updatable_programs
                                .retain(|listed| !listed.eq_ignore_ascii_case(&program));
                        }
                        self.uninstall_confirm = None;
                        self.care_fetched_at = None;
                    }
                    if ui.button("창을 보여 주고 지우기").clicked() {
                        self.uninstall_message = self.request_visible(
                            json!({ "action": "uninstall", "program": program }),
                            &format!("\"{name}\" 지우기"),
                        );
                        self.uninstall_confirm = None;
                    }
                    if ui.button("취소").clicked() {
                        self.uninstall_confirm = None;
                    }
                });
            });
        }
        if !care.pending_uninstalls.is_empty() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.small("지우기를 기다리는 중");
            });
        }
        if !self.uninstall_message.is_empty() {
            ui.small(&self.uninstall_message);
        }
        if !care.state.uninstalls.is_empty() {
            ui.small("최근 지우기:");
        }
        for run in care.state.uninstalls.iter().rev().take(5) {
            let (color, outcome) = match run.outcome {
                UninstallOutcome::Removed => (GREEN, "지움"),
                UninstallOutcome::NotInstalled => (YELLOW, "설치되어 있지 않음"),
                UninstallOutcome::Failed => (RED, "실패"),
                UninstallOutcome::Refused => (RED, "거절"),
            };
            ui.horizontal_wrapped(|ui| {
                ui.small(local(run.finished_at));
                ui.label(&run.name);
                ui.colored_label(color, outcome);
                if run.left_update_list {
                    ui.small("(업데이트 목록에서도 뺌)");
                }
                if !run.message.is_empty() {
                    ui.small(&run.message);
                }
            });
        }
    }

    /// "설치 파일로 설치하기": a signed installer the service runs with administrator rights
    /// (`system_care::installer`), for programs winget cannot install as wanted.
    pub(super) fn installer_ui(&mut self, ui: &mut egui::Ui, care: &CareStatus, protected: bool) {
        crate::style::section(ui, "설치 파일로 설치하기");
        ui.small(
            "winget으로 설치할 수 없는 프로그램(예: 라이선스가 있는 예전 버전)을 설치 파일로 \
             설치합니다. 서명된 설치 파일(.exe, .msi)만 받고, 서명이 없거나 Windows의 구성 \
             요소인 파일은 거절합니다. 설치 방법은 두 가지입니다.",
        );
        ui.small(
            "설치 요청(창 없이): 이 PC의 서비스(SYSTEM)가 관리자 권한으로, 화면 없이 설치합니다. \
             설치 옵션은 직접 적지 않고, 설치 프로그램의 종류를 고르면 그 종류의 조용한 설치 \
             옵션만 씁니다. 클릭해야 넘어가는 설치 파일은 끝나지 않아 30분 뒤에 멈춥니다. 엄격 \
             모드에서도 바로 됩니다.",
        );
        ui.small(
            "대신 눌러 주며 설치: 서비스가 설치 프로그램을 조용한 옵션 없이, 보이지 않는 \
             화면에서 띄웁니다. 설치 프로그램이 묻는 창의 글자, 단추, 체크 상자, 글자 칸을 따로 \
             뜨는 \"대신 눌러 주기\" 창에 옮겨 보여 주고, 고른 단추는 서비스가 대신 누릅니다. 설치 위치를 \
             바꾸는 단추(\"변경…\", \"찾아보기…\")를 누르면 경로를 적는 칸이 나옵니다. 그 밖에 다른 창을 여는 단추는 누를 수 없습니다. \
             그래서 엄격 모드에서도 바로 됩니다. 창 모양을 읽을 수 없는 설치 프로그램은 멈추고 \
             알려 줍니다.",
        );
        ui.small(
            "창을 보여 주고 설치: 설치 프로그램이 조용한 옵션 없이 이 화면에 창을 띄우고, \
             \"다음\"이나 \"설치\"를 직접 누릅니다. 그 창은 관리자 권한을 가지므로 \
             \"찾아보기\" 같은 곳에서 다른 프로그램도 관리자 권한으로 열 수 있습니다. 그래서 \
             엄격 모드에서는 예약된 업데이트가 되어, 확인 질문에 정해진 횟수만큼 \"예\"라고 \
             답해야 실행됩니다. 엄격 모드에서 실행하는 동안에는 명령 프롬프트, PowerShell, \
             탐색기, 레지스트리 편집기, 작업 관리자, 메모장이 그 안에서 열리면 바로 끄고, 30분이 \
             지나면 모두 끕니다.",
        );
        ui.small(if protected {
            "지금은 엄격 모드이므로 \"창을 보여 주고 설치\"는 예약된 업데이트가 됩니다."
        } else {
            "지금은 엄격 모드가 아니므로 \"창을 보여 주고 설치\"를 누르면 몇 초 뒤에 창이 뜹니다."
        });
        if !self.downloaded_installers.is_empty() {
            ui.small("다운로드 폴더의 설치 파일(누르면 아래 칸에 넣습니다):");
            ui.horizontal_wrapped(|ui| {
                for installer in &self.downloaded_installers {
                    let name = installer
                        .file_name()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_default();
                    if ui.small_button(&name).clicked() {
                        self.install_path = installer.to_string_lossy().to_string();
                        if name.to_lowercase().ends_with(".msi") {
                            self.install_kind = InstallerKind::Msi;
                        } else if self.install_kind == InstallerKind::Msi {
                            self.install_kind = InstallerKind::InstallShield;
                        }
                    }
                }
            });
        }
        ui.horizontal(|ui| {
            ui.label("설치 파일:");
            ui.add(
                egui::TextEdit::singleline(&mut self.install_path)
                    .hint_text(r"예: C:\Users\나\Downloads\CSP_504w_setup.exe")
                    .desired_width(360.0),
            );
        });
        ui.horizontal(|ui| {
            ui.label("설치 프로그램 종류:");
            egui::ComboBox::from_id_salt("installer_kind")
                .selected_text(self.install_kind.label())
                .show_ui(ui, |ui| {
                    for kind in InstallerKind::ALL {
                        ui.selectable_value(&mut self.install_kind, kind, kind.label());
                    }
                });
        });
        ui.small(
            "종류를 모르면 설치 파일을 만든 회사의 안내를 보세요. Clip Studio Paint는 \
             InstallShield(/s)입니다. 종류를 잘못 고르면 설치 파일이 창을 띄우고 기다리다가 30분 \
             뒤에 멈춥니다.",
        );
        let waiting = !care.pending_installs.is_empty() || care.state.installing.is_some();
        ui.horizontal(|ui| {
            let ready = !self.install_path.trim().is_empty();
            if ui
                .add_enabled(ready, egui::Button::new("설치 요청"))
                .clicked()
            {
                self.install_message = match call_value(
                    self.session,
                    "install_program",
                    json!({ "path": self.install_path.trim(), "kind": self.install_kind }),
                ) {
                    Ok(_) => "서명을 확인했고, 서비스에 설치를 맡겼습니다. 몇 초 뒤에 시작됩니다."
                        .to_string(),
                    Err(error) => error,
                };
                self.care_fetched_at = None;
            }
            if ui
                .add_enabled(ready, egui::Button::new("대신 눌러 주며 설치"))
                .clicked()
            {
                let file_name = std::path::Path::new(self.install_path.trim())
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default();
                self.install_message = self.request_visible(
                    json!({
                        "action": "install",
                        "path": self.install_path.trim(),
                        "kind": self.install_kind,
                        "mode": "relayed",
                    }),
                    &format!("{file_name} 설치"),
                );
            }
            if ui
                .add_enabled(ready, egui::Button::new("창을 보여 주고 설치"))
                .clicked()
            {
                let file_name = std::path::Path::new(self.install_path.trim())
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default();
                self.install_message = self.request_visible(
                    json!({
                        "action": "install",
                        "path": self.install_path.trim(),
                        "kind": self.install_kind,
                    }),
                    &format!("{file_name} 설치"),
                );
            }
            if waiting {
                ui.spinner();
                ui.small(match &care.state.installing {
                    Some(name) => format!("{name} 설치 중"),
                    None => "설치를 기다리는 중".to_string(),
                });
            }
        });
        if !self.install_message.is_empty() {
            ui.small(&self.install_message);
        }
        if !care.state.installs.is_empty() {
            ui.small("최근 설치:");
        }
        for run in care.state.installs.iter().rev().take(5) {
            let (color, outcome) = match run.outcome {
                InstallOutcome::Installed => (GREEN, "설치함"),
                InstallOutcome::RestartNeeded => (YELLOW, "설치함(다시 시작 필요)"),
                InstallOutcome::Failed => (RED, "실패"),
                InstallOutcome::Refused => (RED, "거절"),
            };
            ui.horizontal_wrapped(|ui| {
                ui.small(local(run.finished_at));
                ui.label(&run.file_name);
                ui.small(format!("서명: {}", run.publisher));
                ui.colored_label(color, outcome);
                if !run.message.is_empty() {
                    ui.small(&run.message);
                }
            });
        }
        self.visible_runs_ui(ui, care);
    }

    /// Ask for an install or uninstall with its windows on this screen (`program_visible`):
    /// what to tell the user (in force now, or scheduled in strict mode).
    pub(super) fn request_visible(&mut self, params: serde_json::Value, what: &str) -> String {
        self.visible_message.clear();
        self.care_fetched_at = None;
        // The scheduled update shows up in the settings snapshot.
        self.fetched_at = None;
        let relayed = params["mode"] == json!("relayed");
        match call_value(self.session, "program_visible", params) {
            Ok(_) if relayed => format!(
                "서비스가 보이지 않는 화면에서 {what}을(를) 시작합니다. 설치 프로그램이 무언가를 \
                 물으면 \"대신 눌러 주기\" 창이 따로 떠서 보여 줍니다."
            ),
            Ok(reply) => {
                let first_question = reply["permission"]["scheduled"][0]["first_question_at"]
                    .as_str()
                    .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
                    .map(|time| local(time.with_timezone(&Utc)));
                match first_question {
                    Some(at) => format!(
                        "엄격 모드라서 {what}을(를) 예약된 업데이트로 만들었습니다. {at}부터 확인 \
                         질문이 나오고, 정해진 횟수만큼 \"예\"라고 답하면 이 화면에 창이 뜹니다."
                    ),
                    None => format!(
                        "{what}의 창이 몇 초 뒤에 이 화면에 뜹니다. 창의 안내대로 눌러 주세요."
                    ),
                }
            }
            Err(error) => error,
        }
    }

    /// What the service does now, and the installs and uninstalls with windows waiting, each
    /// with a button that stops it or gives it up. Above the folded list, so that what holds a
    /// new one up is seen.
    pub(super) fn visible_now_ui(
        &mut self,
        ui: &mut egui::Ui,
        care: &CareStatus,
        snapshot: &SettingsSnapshot,
    ) {
        let going_on = care.state.going_on();
        if care.pending_visible.is_empty() && going_on.is_empty() {
            // What a button here did is told until the next one starts or waits.
            if !self.visible_message.is_empty() {
                ui.small(&self.visible_message);
            }
            return;
        }
        ui.strong("지금 하거나 기다리는 설치·지우기");
        let allowed: Vec<&str> = snapshot
            .files
            .get("ai_focus")
            .and_then(|settings| settings[system_care::visible::FIELD].as_array())
            .map(|labels| labels.iter().filter_map(|label| label.as_str()).collect())
            .unwrap_or_default();
        for running in &going_on {
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                if let Some(message) = stop_button(ui, self.session) {
                    self.visible_message = message;
                }
                ui.small(format!("{running}: 진행 중(최대 30분)"));
            });
        }
        for request in &care.pending_visible {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .small_button("그만두기")
                    .on_hover_text("아직 시작하지 않은 이 요청을 없앱니다.")
                    .clicked()
                {
                    self.visible_message = match call_value(
                        self.session,
                        "program_visible_cancel",
                        json!({ "id": request.id }),
                    ) {
                        Ok(_) => format!("{} 요청을 없앴습니다.", request.action.describe()),
                        Err(error) => error,
                    };
                    self.care_fetched_at = None;
                    self.fetched_at = None;
                }
                ui.label(request.action.describe());
                if request.mode == system_care::visible::VisibleMode::Relayed {
                    ui.colored_label(GREEN, "대신 눌러 주기");
                    ui.small(if !going_on.is_empty() {
                        format!(
                            "지금 하는 작업({})이 끝나면 시작합니다.",
                            going_on.join(", ")
                        )
                    } else if care.installed_waiting {
                        "서비스가 설치된 프로그램 목록을 읽고 있습니다. 다 읽으면 시작합니다.".into()
                    } else {
                        "곧 시작합니다.".to_string()
                    });
                } else if allowed.contains(&request.label.as_str()) {
                    ui.colored_label(GREEN, "허락됨");
                    ui.small("이 계정이 화면에 있으면 곧 창이 뜹니다.");
                } else {
                    ui.colored_label(YELLOW, "창을 보여 주기: 확인 기다리는 중");
                    ui.small(
                        "엄격 모드라서 \"예약된 업데이트\"의 확인 질문에 답해야 시작합니다. 바로 하려면 \
                         \"대신 눌러 주며\" 쪽을 누르세요. 그러면 이 요청은 없어집니다.",
                    );
                }
            });
        }
        if !self.visible_message.is_empty() {
            ui.small(&self.visible_message);
        }
    }

    /// The last installs and uninstalls with windows (shown or relayed).
    pub(super) fn visible_runs_ui(&self, ui: &mut egui::Ui, care: &CareStatus) {
        use system_care::visible::VisibleOutcome;
        if care.state.visible_runs.is_empty() {
            return;
        }
        ui.add_space(4.0);
        ui.strong("최근에 창을 보여 주거나 대신 눌러 준 설치·지우기");
        for run in care.state.visible_runs.iter().rev().take(5) {
            let (color, outcome) = match run.outcome {
                VisibleOutcome::Done => (GREEN, "끝남"),
                VisibleOutcome::RestartNeeded => (YELLOW, "끝남(다시 시작 필요)"),
                VisibleOutcome::Failed => (RED, "실패"),
                VisibleOutcome::Refused => (RED, "거절"),
                VisibleOutcome::NotAllowed => (YELLOW, "허락받지 못함"),
            };
            ui.horizontal_wrapped(|ui| {
                ui.small(local(run.finished_at));
                ui.label(run.action.describe());
                ui.colored_label(color, outcome);
                if !run.message.is_empty() {
                    ui.small(&run.message);
                }
            });
        }
    }
}

/// The installers (`.exe`, `.msi`) in the user's Downloads folder, newest first, at most 8.
pub(super) fn downloaded_installers() -> Vec<PathBuf> {
    let Some(folder) = directories::UserDirs::new()
        .and_then(|user_folders| user_folders.download_dir().map(PathBuf::from))
    else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut installers: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let extension = path.extension()?.to_string_lossy().to_lowercase();
            if extension != "exe" && extension != "msi" {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, path))
        })
        .collect();
    installers.sort_by_key(|installer| std::cmp::Reverse(installer.0));
    installers
        .into_iter()
        .take(8)
        .map(|(_, path)| path)
        .collect()
}
