//! Responsibility: Draw device sync on the Settings tab: the sync state, the devices on the
//! server, and pairing a phone (its code and QR code).

use super::*;
use agent_api::user_api::RuleRight;
use chrono::{DateTime, Utc};

impl SettingsTab {
    /// The phone app: since rc.128 a phone logs in to the account and is a device of its own
    /// (the owner: "핸드폰에서도 할일, 일하기 탭의 모든 기능을 사용할 수 있게 만들 수는 없나");
    /// how to install it and log in, and the phones the older app connected with a code, to take
    /// off.
    pub(super) fn phones_ui(&mut self, ui: &mut egui::Ui, sync: &agent_api::user_api::SyncStatus) {
        egui::CollapsingHeader::new("휴대폰")
            .id_salt("sync_phones")
            .default_open(self.phone_guide_open)
            .show(ui, |ui| {
                ui.label(
                    "휴대폰 앱(\"Digital Wellbeing\", 안드로이드)은 이 PC와 같은 계정으로 로그인하면 \
                     기기 하나가 됩니다. 일하기 탭과 할 일 탭의 기능을 모두 쓰고, 할 일 목록, 지금 할 \
                     일, 설정을 PC와 함께 씁니다. PC가 꺼져 있어도 휴대폰에서 할 일을 받고 보고할 수 \
                     있습니다. 로그인한 휴대폰은 위의 기기 목록에 나옵니다.",
                );
                ui.small(
                    "휴대폰과 서버 사이는 암호화하지 않습니다(HTTP). 비밀번호는 서버에 보내지 않지만, \
                     공용 와이파이에서는 같은 와이파이의 다른 사람이 오가는 내용을 엿볼 수 있습니다.",
                );
                let label = if self.phone_guide_open {
                    "설치 안내 닫기"
                } else {
                    "휴대폰 앱 설치 안내"
                };
                if ui.button(label).clicked() {
                    self.phone_guide_open = !self.phone_guide_open;
                }
                if self.phone_guide_open {
                    ui.group(|ui| {
                        ui.label(
                            "1. 휴대폰의 카메라로 이 QR 코드를 찍거나 아래 주소를 열어 앱을 내려받아 \
                             설치합니다. 설치할 때 \"출처를 알 수 없는 앱\"을 허용해야 합니다. 새 \
                             버전도 같은 주소에서 내려받습니다.",
                        );
                        let app = agent_api::user_api::PHONE_APP_DOWNLOAD;
                        qr_code(ui, app, &mut self.phone_app_qr);
                        copyable(ui, app);
                        ui.label("2. 앱을 열고 서버 주소, 이름, 비밀번호를 넣고 \"로그인\"을 누릅니다.");
                        ui.horizontal_wrapped(|ui| {
                            ui.label("서버 주소:");
                            copyable(ui, &sync.server_url);
                        });
                        ui.small(
                            "이름과 비밀번호는 이 PC에 로그인할 때 쓴 것과 같습니다. 로그인하면 휴대폰이 \
                             계정의 파일과 API 키를 받아 옵니다.",
                        );
                    });
                }
                if !self.phone_message.is_empty() {
                    ui.colored_label(RED, &self.phone_message);
                }
                if sync.phones.is_empty() {
                    return;
                }
                ui.label("예전 휴대폰 앱이 코드로 연결한 휴대폰(새 앱에서 로그인하면 끊어도 됩니다):");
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
             그대로이면 설정 탭 → 시스템 → 프로그램 업데이트에서 직접 업데이트하세요.",
        );
    }
    for device in &sync.outdated_devices {
        ui.colored_label(
            YELLOW,
            format!(
                "업데이트해야 다시 동기화하는 다른 기기: {device} (PC는 켜지면 저절로 업데이트하고, 휴대폰은 앱에서 \"새 버전 내려받기\"로 설치합니다)"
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
    let time_text = |time: DateTime<Utc>| {
        time.with_timezone(&chrono::Local)
            .format("%m월 %d일 %H:%M")
            .to_string()
    };
    if let Some(RuleRight::Waits { until }) = sync.rule_rights.get(&sync.device_id) {
        let when = match until {
            Some(until) => format!("{} 뒤에 이미 쓰던 기기가 켜져 있으면", time_text(*until)),
            None => "이미 쓰던 기기가 켜져서 이 PC를 본 뒤 정해진 시간이 지나면".to_string(),
        };
        crate::style::notice(
            ui,
            crate::style::Tone::Warning,
            format!(
                "이 PC는 새 기기라서 아직 다른 기기의 내용을 바꿀 수 없습니다. {when} 권한을 받습니다. \
                 그때까지 이 PC에서 바꾼 할 일과 설정은 이 PC에만 적용되고, 권한을 받으면 다른 \
                 기기에도 전해집니다. 엄격 모드가 꺼져 있으면 기다리지 않습니다."
            ),
        );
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
            ui.small(
                "\"내용 바꾸기\"가 가능한 기기는 자기가 바꾼 것에 서명해서 보냅니다. 엄격 모드에서는 \
                 서명이 없는 변경을 다른 기기들이 받지 않습니다. 새로 로그인한 기기는 이미 쓰던 \
                 기기가 그 기기를 처음 본 때부터 설정 예약의 확인이 모두 끝나는 데 걸리는 시간(처음 \
                 값은 6시간)이 지나야 가능해집니다.",
            );
            egui::Grid::new("sync_device_list")
                .striped(true)
                .num_columns(5)
                .show(ui, |ui| {
                    for heading in ["기기", "이름", "버전", "마지막 동기화", "내용 바꾸기"] {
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
                            time_text(seen)
                        }));
                        ui.label(match sync.rule_rights.get(&device.id) {
                            Some(RuleRight::Has) => "가능".to_string(),
                            Some(RuleRight::Waits { until: Some(until) }) => {
                                format!("{}까지 기다림", time_text(*until))
                            }
                            Some(RuleRight::Waits { until: None }) => "기다림".to_string(),
                            None => "-".to_string(),
                        });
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
