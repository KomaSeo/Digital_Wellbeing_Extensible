//! Responsibility: Draw the AI usage views the Statistics tab shows: the cost table by purpose
//! and day, and the window-check escalation.

use super::*;

/// Calls and estimated cost today and this month, all users together.
/// What each kind of AI call is for, in Korean: (name, what it does).
pub(super) fn purpose_label(purpose: &str) -> (&str, &str) {
    match purpose {
        "focus check" => (
            "창 검사(AI 검사)",
            "창을 검사할 때 먼저 묻는 약한 모델이 화면 캡처와 창 제목을 봅니다",
        ),
        "focus escalation sonnet" => (
            "창 검사(중간 모델로 넘김)",
            "약한 모델이 딴짓으로 본 창을 중간 모델이 다시 볼 때",
        ),
        "focus escalation opus" => (
            "창 검사(강한 모델로 넘김)",
            "중간 모델도 딴짓으로 본 창을 강한 모델이 다시 볼 때",
        ),
        "focus escalation" => (
            "창 검사(윗단계 모델, 예전 기록)",
            "rc.54~rc.57: Sonnet과 Opus가 다시 본 창 검사를 나누지 않고 셈",
        ),
        "focus recheck" => (
            "창 다시 검사(싼 모델)",
            "예전 버전: 이미 판정한 창을 다시 검사할 때 싼 모델이 먼저 봄",
        ),
        "access review" => ("접근 요청 심사", "차단 탭의 접근 요청"),
        "privacy review" => ("프라이버시 요청 심사", "창을 AI가 보지 않게 해 달라는 요청"),
        "planner pick" => (
            "할 일 고르기",
            "\"할 일 받기\"나 \"다른 일 받기\"를 누를 때",
        ),
        "planner review" => (
            "변경 요청 심사",
            "끝냈다, 연장하기, 이미 처리했어요, 일이 변경되었어요",
        ),
        "to-do change review" => ("할 일 변경 심사", "할 일 추가, 고치기, 지우기"),
        "to-do fill" => ("빈칸 자동 채우기", "할 일 양식의 \"빈칸 자동 채우기\""),
        "usage rules" => ("프로그램 사용 규칙 고르기", "일을 시작할 때마다"),
        "reflection rules" => (
            "돌아보기에서 고칠 규칙 찾기",
            "돌아보기 탭의 \"AI로 고칠 규칙 찾기\"",
        ),
        "appointment review" => ("약속 심사", "약속 추가"),
        "week plan" => (
            "7일 계획(없앤 기능)",
            "rc.137까지 통계 탭에 있던 앞으로 7일 계획",
        ),
        "assistant" => ("AI 비서(없앤 기능)", "rc.78까지 있던 AI 비서 탭의 대화"),
        "model comparison" => (
            "모델 비교",
            "질문 중 일부를 다른 크기의 모델에게도 물어 답을 비교하던 기능(rc.137까지)",
        ),
        "connection check" => (
            "연결 확인",
            "크레딧이 없을 때 30초마다 보내는 가장 짧은 메시지",
        ),
        // The rule simulation (설정 탭 → AI 규칙 → 시뮬레이션 돌려보기).
        "simulation: planner pick" => ("시뮬레이션: 할 일 고르기", "시뮬레이션 돌려보기"),
        "simulation: planner review" => ("시뮬레이션: 변경 요청 심사", "시뮬레이션 돌려보기"),
        "simulation: to-do change review" => ("시뮬레이션: 할 일 변경 심사", "시뮬레이션 돌려보기"),
        "simulation: appointment review" => ("시뮬레이션: 약속 심사", "시뮬레이션 돌려보기"),
        "simulation: usage rules" => (
            "시뮬레이션: 프로그램 사용 규칙 고르기",
            "시뮬레이션 돌려보기",
        ),
        "simulation: week plan" => ("시뮬레이션: 7일 계획", "시뮬레이션 돌려보기"),
        other => (other, ""),
    }
}

/// How often a window check was passed on from the weak model to the medium one and from there to the strong one, of
/// every user (the owner: "창 검사에서 fallback이 얼마나 되었는지 알려주는 창도 띄워주도록").
pub(crate) fn escalation_ui(ui: &mut egui::Ui, snapshot: &SettingsSnapshot) {
    const FIRST: &str = "focus check";
    const TO_SONNET: &str = "focus escalation sonnet";
    const TO_OPUS: &str = "focus escalation opus";
    const UNSPLIT: &str = "focus escalation";
    let columns = UsageColumns::gather(snapshot);
    crate::style::section(ui, "창 검사 단계");
    ui.small(
        "창 검사는 약한 모델에게 먼저 묻습니다. 약한 모델이 딴짓으로 본 창과 답에서 빠진 창만 중간 \
         모델에게 넘기고, 중간 모델도 딴짓으로 본 창만 강한 모델에게 넘깁니다. 넘긴 비율이 높을수록 \
         비용이 많이 듭니다. 비율은 약한 모델의 검사 수에 대한 비율입니다. 모델은 설정 탭에서 고릅니다.",
    );
    let calls = |rows: &BTreeMap<String, Vec<Totals>>, purpose: &str| -> Vec<Totals> {
        UsageColumns::column_totals(rows, Some(purpose))
    };
    let share = |part: u64, whole: u64| {
        if whole == 0 {
            format!("{part}번")
        } else {
            format!("{part}번 ({:.0}%)", part as f64 / whole as f64 * 100.0)
        }
    };
    // One row per day, newest first, and a row for the last 24 hours on top.
    let mut table: Vec<(String, [Totals; 4])> = Vec::new();
    let mut add_rows = |rows: &BTreeMap<String, Vec<Totals>>,
                        labels: Vec<String>,
                        sum_all: bool| {
        let parts = [FIRST, TO_SONNET, TO_OPUS, UNSPLIT].map(|purpose| calls(rows, purpose));
        let width = labels.len();
        let mut lines: Vec<(String, [Totals; 4])> = (0..width)
            .map(|column| {
                (
                    labels[column].clone(),
                    [0, 1, 2, 3].map(|part| parts[part].get(column).cloned().unwrap_or_default()),
                )
            })
            .collect();
        if sum_all {
            let mut summed: [Totals; 4] = Default::default();
            for (_, line) in &lines {
                for (sum, part) in summed.iter_mut().zip(line) {
                    sum.merge(part);
                }
            }
            lines = vec![("최근 24시간".to_string(), summed)];
        }
        table.extend(lines);
    };
    add_rows(
        &columns.by_hour,
        vec![String::new(); columns.hours.len()],
        true,
    );
    add_rows(
        &columns.by_day,
        columns
            .days
            .iter()
            .map(|date| date.format("%m-%d").to_string())
            .collect(),
        false,
    );
    egui::Grid::new("check_escalation")
        .striped(true)
        .num_columns(5)
        .show(ui, |ui| {
            for heading in [
                "기간",
                "약한 모델 검사",
                "중간 모델로 넘김",
                "강한 모델로 넘김",
                "창 검사 비용",
            ] {
                ui.strong(heading);
            }
            ui.end_row();
            for (label, [first, to_sonnet, to_opus, unsplit]) in &table {
                ui.label(label);
                ui.label(format!("{}번", first.calls));
                ui.label(share(to_sonnet.calls, first.calls));
                ui.label(share(to_opus.calls, first.calls));
                ui.label(format!(
                    "${:.2}",
                    first.cost_usd + to_sonnet.cost_usd + to_opus.cost_usd + unsplit.cost_usd
                ));
                ui.end_row();
            }
        });
    let unsplit: u64 = table.iter().skip(1).map(|(_, line)| line[3].calls).sum();
    if unsplit > 0 {
        ui.small(format!(
            "rc.57까지는 Sonnet과 Opus가 다시 본 검사를 나누지 않고 셌습니다. 최근 7일의 그 기록 \
             {unsplit}번은 넘김 칸에 넣지 않았습니다(비용에는 들어 있습니다)."
        ));
    }
}

/// Every user's usage in the last seven days (one column per local day) and in
/// the last 24 hours (one column per hour), per feature; the newest first, so today shows
/// without scrolling. The owner: "최근 7일을 하루하루
/// 보여줘. 그래야 내가 하루 보고 하루 고치고 하루 보고 하루 고치고 하지" and "최근 24시간
/// AI 사용량도 같은 포멧으로 보여줘".
pub(super) struct UsageColumns {
    days: Vec<chrono::NaiveDate>,
    hours: Vec<DateTime<Utc>>,
    /// Feature -> totals per day, and per hour.
    by_day: BTreeMap<String, Vec<Totals>>,
    by_hour: BTreeMap<String, Vec<Totals>>,
}

impl UsageColumns {
    fn gather(snapshot: &SettingsSnapshot) -> Self {
        let today = Local::now().date_naive();
        let days: Vec<chrono::NaiveDate> = (0..7)
            .map(|back| today - chrono::Duration::days(back))
            .collect();
        let this_hour = ai_client::usage::start_of_hour(Utc::now());
        let hours: Vec<DateTime<Utc>> = (0..24)
            .map(|back| this_hour - chrono::Duration::hours(back))
            .collect();
        let mut by_day: BTreeMap<String, Vec<Totals>> = BTreeMap::new();
        let mut by_hour: BTreeMap<String, Vec<Totals>> = BTreeMap::new();
        for value in snapshot.usage.values() {
            let log: UsageLog = from_value(value);
            for (column, date) in days.iter().enumerate() {
                for (purpose, totals) in log.day(*date).by_purpose {
                    by_day
                        .entry(purpose)
                        .or_insert_with(|| vec![Totals::default(); days.len()])[column]
                        .merge(&totals);
                }
            }
            for (column, hour) in hours.iter().enumerate() {
                let Some(bucket) = log.hours.get(hour) else {
                    continue;
                };
                for (purpose, totals) in &bucket.by_purpose {
                    by_hour
                        .entry(purpose.clone())
                        .or_insert_with(|| vec![Totals::default(); hours.len()])[column]
                        .merge(totals);
                }
            }
        }
        Self {
            days,
            hours,
            by_day,
            by_hour,
        }
    }

    /// What one feature (or all, `None`) cost in each column.
    fn column_totals(rows: &BTreeMap<String, Vec<Totals>>, purpose: Option<&str>) -> Vec<Totals> {
        let width = rows.values().next().map_or(0, Vec::len);
        let mut sums = vec![Totals::default(); width];
        for (row_purpose, totals) in rows {
            if purpose.is_none_or(|wanted| wanted == row_purpose) {
                for (sum, totals) in sums.iter_mut().zip(totals) {
                    sum.merge(totals);
                }
            }
        }
        sums
    }
}

/// One table of [`UsageColumns`]: a row per feature (most expensive first), a column per day or
/// hour, and a total row and column. A cell shows the cost and the calls; its tooltip, the
/// tokens and the average per call.
pub(super) fn usage_table(
    ui: &mut egui::Ui,
    id: &str,
    headings: &[String],
    rows: &BTreeMap<String, Vec<Totals>>,
) {
    if rows.is_empty() {
        ui.label("AI를 부르지 않았습니다.");
        return;
    }
    let sum = |totals: &[Totals]| {
        let mut sum = Totals::default();
        for column in totals {
            sum.merge(column);
        }
        sum
    };
    let mut ordered: Vec<(&String, &Vec<Totals>)> = rows.iter().collect();
    ordered.sort_by(|left, right| sum(right.1).cost_usd.total_cmp(&sum(left.1).cost_usd));
    let cell = |ui: &mut egui::Ui, totals: &Totals| {
        if totals.calls == 0 {
            ui.weak("-");
            return;
        }
        ui.label(format!("${:.2}\n{}번", totals.cost_usd, totals.calls))
            .on_hover_text(format!(
                "입력 {} 토큰(캐시 읽기 {}, 캐시 쓰기 {}) · 출력 {} 토큰 · 한 번에 평균 ${:.4}",
                totals.input_tokens + totals.cache_read_tokens + totals.cache_write_tokens,
                totals.cache_read_tokens,
                totals.cache_write_tokens,
                totals.output_tokens,
                totals.cost_usd / totals.calls as f64
            ));
    };
    egui::ScrollArea::horizontal().id_salt(id).show(ui, |ui| {
        egui::Grid::new(id)
            .striped(true)
            .num_columns(headings.len() + 2)
            .show(ui, |ui| {
                ui.strong("기능");
                for heading in headings {
                    ui.strong(heading);
                }
                ui.strong("합계");
                ui.end_row();
                for (purpose, totals) in &ordered {
                    let (name, what) = purpose_label(purpose);
                    ui.label(name).on_hover_text(what);
                    for column in totals.iter() {
                        cell(ui, column);
                    }
                    cell(ui, &sum(totals));
                    ui.end_row();
                }
                let all = UsageColumns::column_totals(rows, None);
                ui.strong("합계");
                for column in &all {
                    cell(ui, column);
                }
                cell(ui, &sum(&all));
                ui.end_row();
            });
    });
}

/// The AI usage of every user, per feature: the last seven days one day at a time, and the
/// last 24 hours one hour at a time.
pub(crate) fn usage_ui(ui: &mut egui::Ui, snapshot: &SettingsSnapshot) {
    let columns = UsageColumns::gather(snapshot);
    ui.strong("최근 7일 AI 사용량(하루씩, 추정)");
    let weekday = |date: &chrono::NaiveDate| {
        ["월", "화", "수", "목", "금", "토", "일"][date.weekday().num_days_from_monday() as usize]
    };
    let day_headings: Vec<String> = columns
        .days
        .iter()
        .map(|date| format!("{} ({})", date.format("%m-%d"), weekday(date)))
        .collect();
    usage_table(ui, "usage_by_day", &day_headings, &columns.by_day);
    ui.add_space(8.0);
    ui.strong("최근 24시간 AI 사용량(한 시간씩, 추정)");
    let hour_headings: Vec<String> = columns
        .hours
        .iter()
        .map(|hour| hour.with_timezone(&Local).format("%d일 %H시").to_string())
        .collect();
    usage_table(ui, "usage_by_hour", &hour_headings, &columns.by_hour);
    ui.small(
        "비용은 토큰 수와 가격표로 계산한 추정입니다. 실제 청구액은 Claude Console에서 확인하세요. 기능 \
         이름 위에 마우스를 올리면 그 기능이 언제 AI를 부르는지, 칸 위에 올리면 토큰과 한 번에 \
         평균 비용이 나옵니다. 표가 넓으면 옆으로 밉니다. 시간별 기록은 이 버전부터 쌓입니다.",
    );
}
