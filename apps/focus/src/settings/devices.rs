//! Responsibility: Draw device sync on the Settings tab: the sync state, the devices on the
//! server, and pairing a phone (its code and QR code).

use super::*;

impl SettingsTab {
    /// The phones that see the to-do list through the sync server: connecting one with a
    /// one-time code, and taking one off (the owner: "핸드폰에서 할 일 만 관리할 수 있게 만들 수
    /// 있나.").
    pub(super) fn phones_ui(&mut self, ui: &mut egui::Ui, sync: &agent_api::user_api::SyncStatus) {
        egui::CollapsingHeader::new(format!("휴대폰({}대)", sync.phones.len()))
            .id_salt("sync_phones")
            .default_open(self.phone_code.is_some())
            .show(ui, |ui| {
                ui.label(
                    "연결한 휴대폰은 휴대폰 앱(\"DW 할 일\", 안드로이드)에서 할 일 목록을 보고, 할 일을 \
                     추가하거나 고치거나 지우고, 약속을 추가할 수 있습니다. 설정은 바꿀 수 없습니다. \
                     휴대폰이 보낸 변경은 켜져 있는 PC가 할 일 탭에서와 똑같이 처리합니다. 엄격 \
                     모드에서는 AI가 승인해야 적용됩니다.",
                );
                ui.small(
                    "휴대폰과 서버 사이는 암호화하지 않습니다(HTTP). 공용 와이파이에서는 같은 \
                     와이파이의 다른 사람이 할 일 목록을 엿볼 수 있습니다.",
                );
                if ui.button("휴대폰 연결하기").clicked() {
                    match call_value(self.session, "phone_code", json!({})) {
                        Ok(answer) => {
                            let expires_at = serde_json::from_value(answer["expires_at"].clone())
                                .unwrap_or_else(|_| Utc::now());
                            let text = |name: &str| {
                                answer[name].as_str().unwrap_or_default().to_string()
                            };
                            self.phone_code = Some(PhoneCode {
                                code: text("code"),
                                expires_at,
                                server: text("server"),
                                app: text("app"),
                                app_qr: None,
                            });
                            self.phone_message.clear();
                            self.phone_joined = None;
                        }
                        Err(error) => self.phone_message = error,
                    }
                }
                // A phone that joined after the code was made used it: the code is done.
                if let Some(PhoneCode { expires_at, .. }) = &self.phone_code {
                    let made_at = *expires_at
                        - chrono::Duration::minutes(agent_api::user_api::PHONE_CODE_MINUTES);
                    if let Some(phone) = sync
                        .phones
                        .iter()
                        .filter(|phone| phone.paired_at >= made_at)
                        .max_by_key(|phone| phone.paired_at)
                    {
                        self.phone_joined = Some(phone.name.clone());
                        self.phone_code = None;
                    }
                }
                if let Some(name) = &self.phone_joined {
                    ui.colored_label(GREEN, format!("\"{name}\"이(가) 연결되었습니다."));
                }
                if let Some(made) = &mut self.phone_code {
                    if made.expires_at > Utc::now() {
                        ui.group(|ui| {
                            ui.label(
                                "1. 처음 한 번은 휴대폰의 카메라로 이 QR 코드를 찍거나 아래 주소를 \
                                 열어 앱을 내려받아 설치합니다. 설치할 때 \"출처를 알 수 없는 \
                                 앱\"을 허용해야 합니다.",
                            );
                            qr_code(ui, &made.app, &mut made.app_qr);
                            copyable(ui, &made.app);
                            ui.label("2. 휴대폰의 \"DW 할 일\" 앱에 서버 주소와 코드를 넣습니다.");
                            ui.horizontal_wrapped(|ui| {
                                ui.label("서버 주소:");
                                copyable(ui, &made.server);
                            });
                            ui.label(
                                egui::RichText::new(&made.code)
                                    .size(28.0)
                                    .strong()
                                    .monospace(),
                            );
                            ui.small(format!(
                                "코드는 {}까지 한 번만 쓸 수 있습니다. 서버에는 다음 동기화(20초쯤 뒤)에 \
                                 닿으므로, 그 전에 넣으면 \"맞지 않는다\"고 나올 수 있습니다.",
                                local(made.expires_at)
                            ));
                        });
                    } else {
                        ui.small("만든 코드의 시간이 지났습니다. 다시 \"휴대폰 연결하기\"를 누르세요.");
                    }
                }
                if !self.phone_message.is_empty() {
                    ui.colored_label(RED, &self.phone_message);
                }
                for phone in &sync.phones {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("{} — {}에 연결", phone.name, local(phone.paired_at)));
                        let confirming = self.phone_remove_confirm.as_deref() == Some(&phone.id);
                        let label = if confirming {
                            "정말 연결 끊기"
                        } else {
                            "연결 끊기"
                        };
                        if ui.small_button(label).clicked() {
                            if confirming {
                                match call_value(
                                    self.session,
                                    "phone_remove",
                                    json!({ "id": phone.id }),
                                ) {
                                    Ok(_) => self.phone_message.clear(),
                                    Err(error) => self.phone_message = error,
                                }
                                self.phone_remove_confirm = None;
                            } else {
                                self.phone_remove_confirm = Some(phone.id.clone());
                            }
                        }
                    });
                }
            });
    }
}

/// Whether this PC syncs with other devices, and how the last sync went (`docs/sync.md`).
/// Logging in is at the top of this tab ([`crate::login`]).
pub(super) fn sync_ui(ui: &mut egui::Ui, sync: Option<&agent_api::user_api::SyncStatus>) {
    crate::style::section(ui, "기기 동기화");
    let Some(sync) = sync else {
        ui.weak(
            "이 PC는 다른 기기와 동기화하지 않습니다. 동기화를 켜려면 이 탭 맨 위의 \
             \"여러 기기 동기화: 서버에 로그인하거나 회원가입하기\"를 엽니다.",
        );
        return;
    };
    ui.label(format!(
        "이 PC는 \"{}\"라는 이름으로 {} 서버와 동기화합니다.",
        sync.device_id, sync.server_url
    ));
    match sync.last_success {
        Some(time) => ui.label(format!(
            "마지막 동기화: {}",
            time.with_timezone(&chrono::Local)
                .format("%m월 %d일 %H:%M:%S")
        )),
        None => ui.label("아직 한 번도 동기화하지 못했습니다."),
    };
    if let Some(error) = &sync.last_error {
        crate::style::notice(
            ui,
            crate::style::Tone::Error,
            format!("마지막 동기화가 실패했습니다: {error}"),
        );
    }
    for refusal in &sync.refused {
        ui.colored_label(YELLOW, format!("서버가 받아들이지 않은 변경: {refusal}"));
    }
    if sync.behind {
        ui.colored_label(
            YELLOW,
            "이 PC는 새 버전을 저절로 받아 설치하고, 설치가 끝나면 다시 동기화합니다. 몇 분 뒤에도 \
             그대로이면 설정 탭 → 시스템 → 이 프로그램 업데이트에서 직접 업데이트하세요.",
        );
    }
    for device in &sync.outdated_devices {
        ui.colored_label(
            YELLOW,
            format!(
                "업데이트해야 다시 동기화하는 다른 PC: {device} (그 PC가 켜지면 저절로 업데이트합니다)"
            ),
        );
    }
    if !sync.outdated_devices.is_empty()
        || sync
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("업데이트"))
    {
        ui.hyperlink_to(
            "새 버전 내려받기(릴리스 페이지)",
            "https://github.com/KomaSeo/Digital_Wellbeing_Extensible/releases",
        );
    }
    devices_ui(ui, sync);
}

/// The paired devices with their version and last sync. The server keeps the list itself:
/// a device that has not synced for 30 days leaves it (never one whose administrator may end
/// the strict mode), and a computer logs in again by itself (the owner: "기기 자동 삭제·추가
/// 기능을 서버에 추가하고 유저 manual 삭제는 없애기").
pub(super) fn devices_ui(ui: &mut egui::Ui, sync: &agent_api::user_api::SyncStatus) {
    if sync.device_details.is_empty() {
        return;
    }
    egui::CollapsingHeader::new(format!("서버에 붙은 기기({}대)", sync.device_details.len()))
        .id_salt("sync_devices")
        .show(ui, |ui| {
            ui.small(format!(
                "서버가 기기 목록을 저절로 관리합니다. 새 컴퓨터는 로그인하면 붙고, 같은 컴퓨터는 \
                 다시 설치해도 같은 기기로 붙습니다. {}일 동안 동기화하지 않은 기기는 서버가 목록에서 \
                 지웁니다. 다만 엄격 모드를 끌 수 있는 컴퓨터는 지우지 않습니다. 지운 컴퓨터를 다시 \
                 켜서 쓰면 저절로 다시 붙습니다.",
                agent_api::user_api::DEVICE_PRUNE_DAYS
            ));
            egui::Grid::new("sync_device_list")
                .striped(true)
                .num_columns(4)
                .show(ui, |ui| {
                    for heading in ["기기", "이름", "버전", "마지막 동기화"] {
                        ui.strong(heading);
                    }
                    ui.end_row();
                    for device in &sync.device_details {
                        let this_pc = device.id == sync.device_id;
                        ui.label(if this_pc {
                            format!("{} (이 PC)", device.id)
                        } else {
                            device.id.clone()
                        });
                        ui.label(&device.name);
                        ui.label(if device.version.is_empty() {
                            "?"
                        } else {
                            device.version.as_str()
                        });
                        ui.label(device.last_seen.map_or("없음".to_string(), |seen| {
                            seen.with_timezone(&chrono::Local)
                                .format("%m월 %d일 %H:%M")
                                .to_string()
                        }));
                        ui.end_row();
                    }
                });
        });
}

/// A sync device as "name (id)", with "— 이 컴퓨터" for this PC.
pub(super) fn device_label(sync: &agent_api::user_api::SyncStatus, id: &str) -> String {
    let named = sync
        .devices
        .iter()
        .find(|(device_id, _)| device_id == id)
        .map(|(_, name)| {
            if name == id {
                name.clone()
            } else {
                format!("{name} ({id})")
            }
        })
        .unwrap_or_else(|| id.to_string());
    if id == sync.device_id {
        format!("{named} — 이 컴퓨터")
    } else {
        named
    }
}

/// Responsibility: Hold a code made for the phone app and what to type next to it.
pub(super) struct PhoneCode {
    code: String,
    expires_at: DateTime<Utc>,
    /// The sync server's address, typed into the app.
    server: String,
    /// Where the phone downloads the app.
    app: String,
    /// `app` as a QR code, made the first time it shows.
    app_qr: Option<egui::TextureHandle>,
}

/// `text` as a QR code a phone camera reads (black on white, whatever the theme).
pub(super) fn qr_code(ui: &mut egui::Ui, text: &str, texture: &mut Option<egui::TextureHandle>) {
    const MODULE_PIXELS: usize = 4;
    const QUIET_MODULES: usize = 4;
    if texture.is_none() {
        let Ok(code) = qrcode::QrCode::new(text.as_bytes()) else {
            return;
        };
        let modules = code.width();
        let colors = code.to_colors();
        let side = (modules + 2 * QUIET_MODULES) * MODULE_PIXELS;
        let mut image = egui::ColorImage::new([side, side], egui::Color32::WHITE);
        for (index, color) in colors.iter().enumerate() {
            if *color != qrcode::Color::Dark {
                continue;
            }
            let column = (index % modules + QUIET_MODULES) * MODULE_PIXELS;
            let row = (index / modules + QUIET_MODULES) * MODULE_PIXELS;
            for pixel_row in row..row + MODULE_PIXELS {
                for pixel_column in column..column + MODULE_PIXELS {
                    image.pixels[pixel_row * side + pixel_column] = egui::Color32::BLACK;
                }
            }
        }
        *texture = Some(ui.ctx().load_texture(
            "phone app link",
            image,
            egui::TextureOptions::NEAREST,
        ));
    }
    if let Some(texture) = texture {
        ui.image((texture.id(), egui::vec2(180.0, 180.0)));
    }
}

/// `text` in bold with a "복사" button next to it.
pub(super) fn copyable(ui: &mut egui::Ui, text: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.strong(text);
        if ui.small_button("복사").clicked() {
            ui.ctx().copy_text(text.to_string());
        }
    });
}
