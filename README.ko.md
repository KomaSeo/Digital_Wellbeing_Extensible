# Digital Wellbeing

[English](README.md) | **한국어**

Digital Wellbeing은 한 사람이 정한 할 일에 집중하도록 돕는 Windows 프로그램입니다. 이 문서는 이 프로그램이 무엇을 하는지, 어떻게 설치하는지, 저장소가 어떻게 이루어져 있는지 설명합니다. 자세한 설명은 `docs/` 폴더의 문서에 있습니다.

## 1. 낱말

- **할 일**: 사용자가 할 일 탭에 넣는 일입니다. 제목, 메모, 마감, 중요도, 예상 시간을 가집니다.
- **지금 할 일**: 할 일 목록에서 AI가 고른, 지금 해야 하는 일 하나입니다. 사용자가 "할 일 받기"를 누르면 AI가 고릅니다.
- **AI 검사**: AI(Claude)가 열린 창과 화면을 보고, 그 창이 지금 할 일에 필요한지 판정하는 것입니다.
- **차단**: AI가 지금 할 일과 상관없다고 판정한 앱을 끄거나 브라우저 탭을 닫는 것입니다. 차단은 시간이 지나도 풀리지 않습니다.
- **접근 요청**: 차단된 앱이나 웹사이트가 일에 필요하다고 AI에게 목적을 적어 보내는 것입니다. AI가 허용하면 그 목적이 임시 상태가 되어, AI가 정한 시간 동안 그 목적으로는 어느 앱이나 사이트든 쓸 수 있습니다.
- **프라이버시 요청**: 지금 할 일을 하는 동안 어떤 앱이나 웹사이트를 AI가 보지 않게 해 달라고 보내는 것입니다. AI가 허용하면 그 앱이나 웹사이트는 검사하지 않고, 그 내용을 AI에게 보내지도 않습니다.
- **임시 상태**: AI가 정하는, 길어야 설정한 최대 길이(기본 하루) 동안 이어지는 사용자의 상황입니다(예: "YouTube 사이트 허용(목적: 엑셀 강의 수강)"). 모든 AI 판단(창 검사, 할 일 고르기, 여러 심사)이 임시 상태를 함께 보고, 어느 AI든 임시 상태를 더하거나 끝낼 수 있습니다. 사용자도 일하기 탭에서 끝낼 수 있습니다.
- **엄격 모드**: 설정을 잠그는 상태입니다. 예전 버전에서는 **설정 보호**라고 불렀습니다. 엄격 모드를 켜기 전(**설정 단계**)에는 모든 설정 변경이 바로 적용됩니다. 엄격 모드를 켠 뒤에는 규칙을 더 엄격하게 만드는 변경만 바로 적용되고, 느슨하게 만드는 변경은 여러 번(기본값은 두 시간 간격으로 세 번) 확인해야 적용됩니다. 설정의 한 항목에 든 변경은 언제나 한꺼번에 적용됩니다. 그 가운데 하나라도 느슨하게 만들면 그 항목은 통째로 기다립니다. 엄격 모드를 끄는 방법은 엄격 모드를 켤 때 관리자 권한과 비밀번호 중에서 고릅니다. 같은 방법으로 엄격 모드를 정한 시간 동안 일시 정지할 수도 있고, 그 시간이 지나면 저절로 다시 켜집니다. 엄격 모드를 끄거나 일시 정지하면 걸린 차단도 모두 풀립니다.
- **서비스와 agent**: 서비스는 관리자 권한(SYSTEM)으로 도는 Windows 서비스입니다. 서비스는 로그인한 계정마다 agent를 하나씩 띄우고, agent가 그 계정의 앱을 감시하고 차단합니다.
- **Focus 앱**: 사용자가 보는 창입니다. 왼쪽부터 일하기, 할 일, 차단, 설정, 통계, 도움말 탭이 있고, 창을 열면 일하기 탭이 먼저 보입니다. 일하기 탭은 AI가 고른 지금 할 일과 변경 요청을 보여 주고, 할 일 탭은 할 일 목록, 약속, 기다리는 일을 서로 다른 탭으로 보여 줍니다.

## 2. 이 프로그램이 하는 일

- 사용자가 할 일을 넣으면, AI가 생활 규칙과 마감을 보고 지금 할 일을 고르고 그 일에 쓸 시간을 정합니다.
- AI가 열린 창을 보고 지금 할 일과 상관없는 앱은 끄고, 상관없는 탭은 닫습니다. 막는 순간 "맞는 차단인가요?" 창이 떠서, 사용자는 그 자리에서 접근을 요청할 수 있습니다.
- 할 일을 끝냈거나, 막혔거나, 시간이 더 필요하면 사용자는 변경 요청을 보내고 AI가 생활 규칙에 비추어 정합니다.
- 약속(시각이 정해진 일), 일시 정지 같은 기능도 있습니다.
- 비상 사용은 AI의 검사가 쉬는 시간입니다. 사용자가 정한 요일과 시각마다 쓸 수 있는 시간이 충전되고, 안 쓴 시간을 모을지, 언제 쓸 수 있는지, 한 번에 얼마나 쓸 수 있는지도 정합니다. 정해진 시간대에 저절로 시작하게 할 수도 있습니다. 엄격 모드에서도 AI의 허락 없이 씁니다.
- 시뮬레이션 돌려보기로 생활 규칙을 적용하기 전에 가상의 하루에서 시험할 수 있습니다. 사용자가 일어난 일(일찍 끝냄, 오래 걸림, 일을 안 함, 감을 못 잡음)을 정하면 AI가 실제처럼 답하고, 고치는 중인 규칙과 지금 규칙이 나란히 돕니다.
- Claude Desktop으로, 말로 이 프로그램을 쓸 수 있습니다.
- 안드로이드 휴대폰 앱("Digital Wellbeing")은 같은 계정으로 로그인해 기기 하나가 됩니다. 일하기 탭과 할 일 탭의 기능(할 일 받기, 보고, 일시 정지, 목록 고치기, 약속)을 모두 쓰고, 플래너와 AI 호출을 휴대폰이 직접 하므로 PC가 모두 꺼져 있어도 됩니다. 앱 검사(안드로이드 접근성)를 켜면 AI가 휴대폰의 앱과 페이지도 보고, 지금 할 일과 상관없으면 홈 화면으로 보냅니다.
- 엄격 모드를 켠 뒤에는 API 키를 망가뜨리거나, 할 일을 받지 않거나, 시간대를 바꾸는 식으로 규칙을 피할 수 없게 막습니다.

## 3. 설치하기

1. 작업에 쓰는 Windows 계정을 표준 사용자로 바꿉니다. 작업 계정이 관리자이면 이 프로그램이 막는 것을 모두 풀 수 있습니다.
2. [릴리스 페이지](https://github.com/KomaSeo/Digital_Wellbeing_Extensible/releases)에서 `DigitalWellbeing-Setup-<버전>.exe`를 내려받아 실행하고, 관리자 비밀번호를 넣습니다.
3. 작업 계정으로 로그인하면 Focus 앱이 뜹니다. 설정 탭에서 Anthropic API 키를 넣고, 생활 규칙을 정하고, 할 일 탭에서 할 일을 넣습니다.
4. 며칠 써 보고 원하는 대로 동작하면, 설정 탭 맨 위에서 끄는 방법을 골라 엄격 모드를 켭니다.

설치와 우회 막기의 자세한 방법은 Focus 앱의 도움말 탭과 [`docs/multi_account.md`](docs/multi_account.md)에 있습니다. 이번 버전에서 바뀐 것은 [`installer/RELEASE_NOTES.md`](installer/RELEASE_NOTES.md)에 있고, 예전 버전에서 바뀐 것은 [릴리스 페이지](https://github.com/KomaSeo/Digital_Wellbeing_Extensible/releases)의 각 릴리스에 있습니다.

## 4. 문서

| 문서 | 내용 |
|---|---|
| [`docs/multi_account.md`](docs/multi_account.md) | 서비스와 agent의 구조, 설치, 데이터 폴더, 엄격 모드, 우회 막기 |
| [`docs/ai_window_check.md`](docs/ai_window_check.md) | AI 창 검사, 차단, 차단 창, 도우미 프로그램, 모든 앱 잠금 |
| [`docs/task_planner.md`](docs/task_planner.md) | 할 일, 지금 할 일 고르기, 변경 요청, 약속 |
| [`docs/access_grants.md`](docs/access_grants.md) | 접근 요청과 프라이버시 요청 |
| [`docs/temporary_states.md`](docs/temporary_states.md) | AI가 정하는 임시 상태와, 모든 AI 호출에 그것을 덧붙이는 방법 |
| [`docs/claude_desktop.md`](docs/claude_desktop.md) | Claude Desktop으로 이 프로그램 쓰기 |
| [`docs/cost_reduction_options.md`](docs/cost_reduction_options.md) | AI 비용을 줄이는 방법과 소유자의 결정 |
| [`docs/linux_and_tests.md`](docs/linux_and_tests.md) | 리눅스에서 개발하고 시험하는 방법 |
| [`docs/sync.md`](docs/sync.md) | 여러 기기 동기화: 서버 설치, 기기 짝짓기, 로그인, 버전 맞추기 |
| [`docs/design_decisions.md`](docs/design_decisions.md) | 기능마다 소유자가 요청한 것과 AI가 정한 세부 |

## 5. 저장소 구성

이 저장소는 Rust 작업 공간(workspace)입니다.

| 경로 | 하는 일 |
|---|---|
| `apps/service` | `digital-wellbeing-service.exe`. 설치와 제거, Windows 서비스, 계정마다의 agent |
| `apps/focus` | `digital-wellbeing-focus.exe`. 사용자가 보는 Focus 앱(egui) |
| `apps/mcp` | `digital-wellbeing-mcp.exe`. Claude Desktop이 쓰는 MCP 서버 |
| `apps/phone` | 휴대폰 앱의 네이티브 라이브러리(`libdigital_wellbeing_phone.so`). 휴대폰 자신의 agent와 동기화이고, `android/`의 안드로이드 앱이 부릅니다 |
| `crates/enforcer` | 프로세스를 살펴보고, 규칙이 막으라는 프로그램과 그 도우미를 끕니다 |
| `crates/ai_window_check` | AI 창 검사, 차단, 접근 요청과 프라이버시 요청 |
| `crates/task_planner` | 할 일 목록과 지금 할 일, 변경 요청과 그 AI 심사. AI 검사와는 `FocusLink` trait으로만 이어집니다 |
| `crates/machine` | 데이터 폴더와 경로, 설정과 엄격 모드(`settings`), 모든 앱 잠금(`lockdown`), 로그인, 세션 |
| `crates/system_care` | 관리자 권한이 필요한 일: winget 프로그램 업데이트, 시간대 지키기, 이 프로그램 업데이트(`self_update`) |
| `crates/agent_api` | agent의 사용자 API(`user_api`), Claude Desktop용 도구(`assistant_tools`), 플래너와 AI 검사를 잇는 `MonitorLink`(`focus_link`) |
| `crates/ai_client` | Claude API 호출, AI 연결 상태, 토큰 사용량과 비용, 임시 상태(`states`). 어느 규칙도 모릅니다 |
| `crates/json_store` | JSON 파일 하나를 메모리에 들고 원자적으로 쓰는 저장소(`JsonStore`) |
| `crates/app_identity` | 이 앱의 실행 파일 이름 |
| `crates/setting_edits` | 설정 파일의 변경을 설정 하나하나로 나누고 적용하는 코드, 규칙이 자기 설정 파일을 설명하는 틀(`SettingsFile`) |
| `crates/browser_pages` | 브라우저 이름, 탭 제목에서 페이지·사이트 읽기, YouTube 채널, 검색어 |
| `crates/agent_runtime` | 기기 하나의 agent(규칙, 창 검사, 플래너, 사용자 API)를 시작하는 것과 그 기기의 동기화 한 번. PC의 서비스와 휴대폰 앱이 함께 씁니다 |
| `crates/sync` | 여러 기기 동기화의 서버와 클라이언트, 암호화, 병합, 로그인 목록 |
| `installer/` | Inno Setup 설치 스크립트, 릴리스 버전과 릴리스 노트 |
| `.github/workflows/` | `ci.yml`(리눅스와 Windows의 테스트, 실제 설치 시험), `release.yml`(배포) |

## 6. 빌드와 테스트

```sh
cargo build --workspace
cargo test --workspace                 # 리눅스에서는 xvfb-run -a cargo test --workspace
```

- 리눅스에서는 X11에서 agent가 돌기 때문에 개발과 끝에서 끝까지 테스트를 할 수 있습니다. 서비스 설치와 설치 파일은 Windows에서만 동작합니다([`docs/linux_and_tests.md`](docs/linux_and_tests.md)).
- 끝에서 끝까지 테스트는 Claude API 대신 테스트 안의 가짜 서버를 씁니다. 진짜 API로 하는 테스트는 `DW_E2E_ANTHROPIC_API_KEY` 환경 변수가 있을 때만 돕니다.

## 7. 배포

`installer/RELEASE_VERSION`의 버전을 올려 push하면 `release.yml`이 Windows에서 빌드하고 시험한 뒤, 설치 파일과 zip을 GitHub 릴리스에 올립니다. 릴리스 노트는 `installer/RELEASE_NOTES.md`의 내용이 그대로 쓰입니다.
