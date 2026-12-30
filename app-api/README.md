# IFA App API — 쿠팡 · 토스 · 네이버페이 · 카카오톡

PhoneUse 스타일의 **실제 아이폰 기반 App API**입니다.
IFA의 QuickJS 레시피(빠른 경로) + 선택적 AI fallback + 머니 가드를 조합해, 봇 차단 없이 **쿠팡 / 토스 / 카카오톡**을 구조화된 JSON API로 다룹니다.

## 구성

- **`recipes/`** — `ifa script` / `ifa run` / MCP `ifa_run`에서 바로 실행되는 QuickJS 레시피 11종
  - 네이버페이(읽기 전용): `naverpay-spending.js`
  - 쿠팡(읽기 전용): `coupang-search.js`, `coupang-product.js`, `coupang-orders.js`
  - 토스(읽기 전용): `toss-accounts.js`, `toss-transactions.js`
  - 카카오톡(읽기 + 2단계 확인 전송): `kakao-chats.js`, `kakao-read.js`, `kakao-send-prepare.js`, `kakao-send-confirm.js`, `kakao-send-cancel.js`
- **`server.mjs`** — 의존성 0개(Node 22 내장 `node:http`) REST API 서버 (`127.0.0.1:8787`)
  - 폰별(`udid`) 직렬 큐 + 비동기 `callId` 폴링 (`GET /v1/apps/calls/:callId`, `waitMs`)
  - 카카오톡 2단계 확인 토큰 스토어 (단일 사용, TTL 만료, 동시 중복 전송 방지)
  - 선택적 AI fallback (`APP_API_AI_FALLBACK_CMD`) 및 읽기 전용 `/v1/apps/:app/ask`
- **`kakao-send.mjs`** — 터미널에서 미리보기 확인 후 `[y/N]` 승인으로 카톡 전송하는 CLI 도우미

---

## 1. 레시피 설치 (`ifa run` / MCP `ifa_run`에서 바로 쓰기)

카카오톡과 토스 레시피는 `ifa`에 내장된 함수를 사용합니다. 레시피를 설치하기 전에 같은 소스 버전으로 빌드한 `ifa`를 사용하세요.

```bash
./app-api/install-recipes.sh
ifa scripts
```

설치 후 바로 실행 예시:

```bash
ifa run coupang-search --arg query="생수 2L" --arg limit=5
ifa run toss-accounts
ifa run kakao-chats --arg limit=10
ifa run kakao-read --arg room="엄마" --arg limit=10
```

### 네이버페이 읽기

네이버페이를 로그인한 상태로 두고 `IFA_UDID`로 기기를 지정합니다. 비밀번호와 Face ID는 소유자가 폰에서 직접 처리합니다.
한 번에 읽을 때는 `ifa script app-api/recipes/naverpay-spending.js --arg months=1`을 씁니다.
결과에는 개인 금융 정보가 있으므로 공개 로그에 남기지 마세요.

여러 달은 전용 실행기로 읽습니다. 시작 월과 종료 월을 모두 포함합니다.

```bash
node app-api/naverpay.mjs "$HOME/private/naverpay" 2025-01 2025-12
```

실행기는 카드별·계좌별로 매달 JSON 파일 한 개를 원자적으로 저장합니다. 폴더 권한은 0700, 파일 권한은 0600입니다.
마지막 인수로 `cards`, `banks`, `balances`, `bills`를 지정하면 카드 거래, 은행 거래, 잔액, 결제 예정 내역 중 하나만 읽습니다.
생략하면 차례로 모두 읽습니다. 전체 목록은 오래 걸릴 수 있으므로 장시간 실행에는 월별로 저장하는 실행기를 사용하세요.
이번 달과 지난달은 매번 읽습니다. 이전 달은 월말 이후 10일이 지난 뒤 읽은 완료 파일만 재사용합니다.
`readAt`은 서울 시간입니다. 없는 경우 파일 수정 시각을 씁니다. 기기나 사용자가 바뀌면 새 폴더를 쓰세요.
각 파일에 목록의 순번 `id`, 해지 여부 `closed`, 표시된 끝 네 자리 `last4`를 기록합니다. 순번은 목록을 읽은 시점의 값입니다.
목록 순서가 달라질 수 있으므로 다른 시점의 파일을 순번만으로 연결하지 마세요.
잠금 또는 인증 화면에서는 최대 10분 동안 읽기만 합니다. 실행 결과가 `unknown`이면 화면을 직접 점검하고 Fleet을 재개한 뒤 다시 실행하세요.

자산홈 미리보기에는 일부 카드와 계좌만 나옵니다. 실행기는 홈에서 카드 상세로 이동한 뒤 월 사용금액에서
해지 카드를 포함한 전체 목록을 읽습니다. 카드 수와 금액 합계가 맞지 않으면 중단합니다.
은행과 증권도 홈에서 각 목록 끝까지 읽고 해지 계좌를 뺀 합계를 확인합니다.
첫 카드 화면의 월을 서울 시간 기준 이번 달과 대조합니다. 이전 월로 갈 때마다 한 달씩 이동했는지 확인합니다.
`coverage`의 `complete`는 끝까지 읽은 내역, `empty`는 앱이 명시한 빈 내역, `partial`은 누락 가능성 또는 합계 차이,
`not_available`은 도달할 수 없었던 월입니다. `totalKRW`는 표시 금액이고 `sumKRW`는 원화 행만 합산한 값입니다.
전액 취소는 합산에서 제외하고 환불은 차감합니다. 부분 취소는 화면에 남은 이용액을 구매로 합산해
`partialCancellation: true`로 표시합니다. 외화는 환산하지 않습니다.

은행 거래는 입금이 양수, 출금이 음수입니다. 본인 계좌 간 이체와 카드대금도 그대로 남깁니다.
계좌번호는 끝 네 자리까지만 저장합니다. 최근 거래부터 이전 거래로 내려가며 거래 후 잔액에서 거래금액을 뺀 값이
직전 잔액과 같은지 확인합니다. 월 경계를 포함해 연결되지 않은 곳은 `breaks`로 집계합니다.
화면에서 이전 기간이 열리지 않으면 표시된 조회 기간 밖은 `not_available`로 남깁니다.

---

## 2. 카카오톡 '보내기' 안전 설정 (`config.toml`)

카카오톡의 전송 버튼이 `"전송"`이면 기본 설정에서도 동작하지만, iOS 버전/언어에 따라 `"보내기"` 또는 `"Send"`로 표시되면 IFA 머니 가드가 기본적으로 차단합니다.

`~/.config/ifa/config.toml`에 아래 옵션을 **직접 추가**한 뒤 `ifa stop`으로 데몬을 재시작하세요:

```toml
[guard]
allow_chat_send_apps = ["com.iwilab.KakaoTalk", "카카오톡"]
```

**안전 보장:**
- `allow_chat_send_apps`는 금융앱이 아닌 지정 메신저에서 순수 채팅 전송 버튼(`보내기` / `Send`)만 허용합니다.
- **카카오톡 안에서 카카오페이 송금·결제·선물하기·금액(`원`) 화면이 열려 있으면 자동으로 다시 차단**됩니다.
- 쿠팡의 `구매`·`결제`·`주문하기`, 토스의 `송금`·`확인`·키패드 차단은 그대로 유지됩니다.

---

## 3. HTTP App API 서버 실행

터미널 1 — 서버:

```bash
export APP_API_TOKEN='<에이전트용 비밀값>'
export APP_API_CONFIRM_TOKEN='<사람 승인용 비밀값>'
node app-api/server.mjs
```

서버를 멈춘 뒤 이 터미널을 계속 쓰면 먼저 `unset APP_API_TOKEN APP_API_CONFIRM_TOKEN`으로 두 비밀값을 지웁니다.

필수 환경변수 (둘 다 비어 있지 않아야 하고 서로 달라야 합니다. 아니면 JSON 오류 한 줄을 남기고 exit 1):

- `APP_API_TOKEN`: 모든 요청(`/health` 포함)에 `Authorization: Bearer <token>` 필수
- `APP_API_CONFIRM_TOKEN`: `/confirm`에는 Bearer에 더해 `X-Confirm-Token` 필수 (에이전트 자가승인 차단)

환경변수 전체: app-api JavaScript가 읽는 변수는 아래 표가 전부입니다. 코드에서는 `lib/settings.mjs`만 읽고, 대기 한도(최대 대기 120초, 기본 대기 30초 등)도 같은 파일의 `LIMITS`에 있습니다.

| 변수 | 기본값 | 바꾸는 것 |
| --- | --- | --- |
| `APP_API_TOKEN` | 없음 (서버 필수) | 모든 HTTP 요청에 필요한 Bearer 토큰. `fleet-cli.mjs`는 `--server`로 보낼 때 씁니다 |
| `APP_API_CONFIRM_TOKEN` | 없음 (서버 필수) | 사람이 `/confirm`에 보내는 `X-Confirm-Token` |
| `APP_API_HOST` | `127.0.0.1` | 서버가 듣는 주소이자 허용하는 `Host` |
| `APP_API_PORT` | `8787` | 서버 포트 |
| `APP_API_SERVER` | 없음 | `fleet-cli.mjs`가 폰을 직접 다루지 않고 부를 실행 중인 서버 주소 |
| `APP_API_AI_FALLBACK_CMD` | 없음 | 레시피 실패 또는 `/ask`에 쓰는 AI fallback 셸 명령 |
| `IFA_BIN` | `ifa` | `ifa` 실행 파일 경로 |
| `IFA_UDID` | 미설정 | 네이버페이를 읽을 기기 |
| `IFA_FLEET_STATE_DIR` | `~/.local/state/ifa/fleet` | 플릿 작업과 폰별 로그 폴더 |
| `IFA_FLEET_ALLOW_INLINE_CODE` | 없음 | `1`이면 플릿 작업에 인라인 스크립트 코드 허용 |
| `IFA_FLEET_GATEWAY_HOSTS` | 없음 | 플릿 게이트웨이 URL이 가리킬 수 있는 호스트 (쉼표 구분) |
| `IFA_SOM_VISION_CMD` | 없음 | 기본 OCR·아이콘 탐지 대신 쓸 셸 명령 |
| `IFA_APPLE_VISION_TIMEOUT_MS` | `2500` | Apple Vision OCR이 다음 방식으로 넘어가기 전 대기 |
| `IFA_DISABLE_APPLE_VISION` | 없음 | `1`이면 Apple Vision OCR 건너뜀 |
| `PYTHON_BIN` | `python3` | SoM 렌더러와 비전 사이드카를 돌리는 Python |
| `XDG_CACHE_HOME` | `~/.cache` | 캐시 위치. 빌드한 Apple Vision 도우미가 그 아래 `ifa-som`에 들어갑니다 |

다른 기기(LAN, Tailscale)에서 부르려면 `APP_API_HOST=0.0.0.0`으로 띄웁니다. 서버는 암호화 없는 HTTP라 토큰이 평문으로 오가므로, 다른 기기에서는 Tailscale처럼 암호화된 경로로 부릅니다.

터미널 2 — 호출: 아래 curl 예제를 실행하기 전에 이 터미널에서도 터미널 1과 같은 값으로 `APP_API_TOKEN`을 export합니다. 사람 승인용 비밀값은 이 터미널에 export하지 않습니다.

```bash
export APP_API_TOKEN='<에이전트용 비밀값>'
curl -sS http://127.0.0.1:8787/health -H "Authorization: Bearer $APP_API_TOKEN"
```

- 토큰이 없거나 틀리면 401입니다.
- `Host` 헤더는 `127.0.0.1`, `localhost`, `[::1]` 또는 설정한 `APP_API_HOST`에 서버가 실제로 듣는 포트를 붙인 값이어야 합니다. 그 밖의 값이나 빠진 `Host`는 403입니다.
- `APP_API_HOST`가 `0.0.0.0` 또는 `::`이면 그 값 대신 이 컴퓨터의 네트워크 인터페이스가 요청 시점에 가진 IP 주소(IPv6는 `[...]`)에 포트를 붙인 값을 허용합니다. `0.0.0.0`·`[::]` 자체와 `localhost` 밖의 도메인 이름은 계속 403입니다.
- `Origin` 헤더를 보내는 요청(브라우저)은 `http://` + 위 허용 Host와 정확히 같을 때만 통과하고, 아니면 403입니다. `Origin`이 없는 요청(curl, `fleet-cli.mjs`)은 이 검사를 통과합니다.

### 쿠팡 (읽기 전용)

```bash
curl -sS -X POST http://127.0.0.1:8787/v1/apps/coupang/search \
  -H "Authorization: Bearer $APP_API_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"query":"무선 마우스","limit":5}'

curl -sS -X POST http://127.0.0.1:8787/v1/apps/coupang/product-details \
  -H "Authorization: Bearer $APP_API_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"query":"무선 마우스","position":1}'

curl -sS -X POST http://127.0.0.1:8787/v1/apps/coupang/orders \
  -H "Authorization: Bearer $APP_API_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"limit":10}'
```

### 토스 (읽기 전용)

휴대폰 잠금을 직접 풀고 실행하세요. Face ID가 나타나면 본인이 인증합니다.
`unlockTimeoutMs`의 기본값은 60초이며 전체 스크립트 제한 시간이 우선합니다.
두 레시피 모두 홈 탭 선택을 확인한 뒤 위로 스크롤해 처음부터 읽습니다.

- `accounts`는 계좌 행의 마지막 원화 금액을 `balance`에 담습니다. 이자와 수익률은 계좌 이름에서 뺍니다.
- `transactions`에서 `account`를 생략하거나 `소비`로 지정하면 이번 달 소비 행을 엽니다.
  계좌를 지정할 때는 홈 행의 전체 이름 또는 쉼표로 구분된 이름을 사용하세요.
  `amount`는 지출인 `purchase`는 음수, 환불인 `refund`와 입금인 `incoming`은 양수, 취소된 원거래인 `cancelled`는 0입니다.
  원래 표시 금액은 `amountText`에 남습니다. 날짜를 찾지 못한 행의 `date`는 `null`입니다.
  한 번에 최대 100회 스크롤하거나 2,000건까지 읽으며 `maxScrolls`와 `limit`으로 줄일 수 있습니다.
- `rawLabel`과 결과에는 금융 정보가 포함됩니다. 출력은 비공개로 보관하세요.

```bash
curl -sS -X POST http://127.0.0.1:8787/v1/apps/toss/accounts \
  -H "Authorization: Bearer $APP_API_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{}'

curl -sS -X POST http://127.0.0.1:8787/v1/apps/toss/transactions \
  -H "Authorization: Bearer $APP_API_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"account":"소비","limit":15}'
```

### 카카오톡 읽기 + 2단계 확인 전송

**읽기:**

```bash
curl -sS -X POST http://127.0.0.1:8787/v1/apps/kakao/chats \
  -H "Authorization: Bearer $APP_API_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"limit":10}'

curl -sS -X POST http://127.0.0.1:8787/v1/apps/kakao/read \
  -H "Authorization: Bearer $APP_API_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"room":"엄마","limit":10}'
```

**보내기 — 1단계 (준비 & 확인 요청, 보내기 UI를 열지 않음):**

`stage` 기본값은 `"verify"`입니다. 채팅방 헤더와 최근 대화만 읽기 전용으로 확인하고 **입력창/보내기 기능을 열지 않은 채** `confirmationId`를 반환합니다. (`"preview_only"`는 폰도 건드리지 않고 내용만 먼저 확인, `"draft"`는 입력창에 초안만 입력 후 정지)

```bash
curl -sS -X POST http://127.0.0.1:8787/v1/apps/kakao/send \
  -H "Authorization: Bearer $APP_API_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"room":"엄마","message":"지금 출발해요","stage":"verify"}'
```

**보내기 — 2단계 (사용자 승인 후 실제 전송 또는 취소):**

```bash
# 승인 & 전송 (1회용 토큰, approve: true + 방 이름 + 메시지 정확히 일치해야 실행)
curl -sS -X POST http://127.0.0.1:8787/v1/apps/kakao/confirmations/<confirmationId>/confirm \
  -H "Authorization: Bearer $APP_API_TOKEN" \
  -H "Content-Type: application/json" \
  -H "X-Confirm-Token: $APP_API_CONFIRM_TOKEN" \
  -d '{"approve":true,"expectedRoom":"엄마","expectedMessage":"지금 출발해요"}'

# 취소 (draft 단계였다면 입력창 초안도 비움)
curl -sS -X POST http://127.0.0.1:8787/v1/apps/kakao/confirmations/<confirmationId>/cancel \
  -H "Authorization: Bearer $APP_API_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{}'
```

**터미널 대화형 도우미:**

```bash
node app-api/kakao-send.mjs --room "엄마" --message "지금 출발해요"
```

---

## 4. Set-of-Mark (`--som`) + `@eN` 타깃팅 + 사람 개입(`pause`/`resume`)

`agent-iphone` 스타일로 **iOS 접근성 트리 + OCR(`Apple Vision` 우선 → `PaddleOCR` 한국어 PP-OCRv5 ONNX → `Tesseract` 폴백) + 텍스트 없는 아이콘 탐지**를 공간 결합해 화면에 `0001..00NN` (`@e1..@eN`) 번호 박스를 오버레이하고, 번호로 바로 탭/입력할 수 있습니다.

- **파란 박스 (`0001 BTN`)**: 일반 AX 컨트롤/텍스트
- **청록/보라 박스 (`0008 OCR` / `ax+vision`)**: 접근성 라벨이 없어 OCR/Vision이 보강·발견한 요소
- **빨간 박스 (`0012 GUARD`)**: IFA 머니 가드 대상(송금·결제·구매 등) — 에이전트가 탭 시도 전 미리 확인 및 1차 차단

### CLI로 바로 쓰기

```bash
# 0) OCR/Vision 환경 점검 (Apple Vision -> PaddleOCR Korean -> Tesseract)
./app-api/som/setup-ocr.sh

# 1) 화면 관찰 + OCR + 텍스트 없는 아이콘 탐지 + SoM 오버레이 PNG 저장
node app-api/som-cli.mjs observe --som --ocr --icons --out /tmp/screen-som.png

# 2) 번호(@e4 또는 0004)로 탭하고 바로 재관찰
node app-api/som-cli.mjs tap @e4 --observe-after --som --icons

# 3) 입력창(@e3)에 검색어 입력 후 재관찰
node app-api/som-cli.mjs type @e3 "생수 2L" --submit --observe-after --som

# 4) Face ID / 암호 해제 대기 후 SoM 관찰
node app-api/som-cli.mjs wait-auth --timeout 30000 --som
```

### MCP 서버로 바로 붙이기 (Claude Code / T3 Code / Codex)

`app-api/mcp-server.mjs`는 화면 관찰과 조작, 쿠팡·토스·카톡 레시피, 기기 제어, 호출 상태 조회, 플릿 관리에 쓰는 **총 26개 툴**을 stdio MCP로 제공합니다. `som_observe`는 인라인 PNG 이미지도 반환합니다.

```bash
claude mcp add ifa-apps -- node /절대경로/app-api/mcp-server.mjs
```

툴 이름:

- `som_observe`, `som_tap`, `som_type`, `som_scroll`, `som_wait_auth`
- `device_pause`, `device_resume`, `device_control_status`, `call_status`
- `coupang_search`, `coupang_product`, `coupang_orders`
- `toss_accounts`, `toss_transactions`
- `kakao_chats`, `kakao_read`, `kakao_send_prepare`, `kakao_send_cancel`, `kakao_send_confirm`
- `fleet_status`, `fleet_sync_devices`, `fleet_enqueue`, `fleet_logs`, `fleet_resume`, `fleet_canary`, `fleet_rollout`

- 응답이 `pending: true`이고 상태가 `queued` 또는 `running`이면, 같은 요청을 다시 보내지 말고 `call_status`에 응답의 `callId`를 넘겨 결과를 확인하세요. 결과가 불명확하거나 호출 기록이 만료되어도 이미 실행됐을 수 있습니다. 재시도 전에 폰 화면을 확인하세요.
- `kakao_send_confirm`은 AI 자가 승인을 막기 위해 **기본 비활성화**되어 있으며, `APP_API_CONFIRM_TOKEN` 환경변수를 설정한 경우에만 해당 `confirm_token`으로 승인 실행할 수 있습니다.

`device_pause`(HTTP는 `/v1/devices/:udid/pause`)로 멈춘 폰에서는 쿠팡·토스·카톡 기능, `/ask`, SoM 조작이 모두 `paused_for_human`으로 끝나고, 화면 관찰(`som_observe`)과 `som_wait_auth`만 실행됩니다.

- 멈추기 전에 줄 서 있던 호출도 차례가 오면 거절됩니다. 폰에 이미 보낸 입력은 취소할 수 없습니다. 입력란을 탭한 뒤에 멈추면 이어지는 텍스트 입력은 보내지 않습니다.
- UDID 없이 멈추면 모든 폰이 멈추고, UDID를 주면 그 폰만 멈춥니다. 플릿 작업에도 똑같이 적용됩니다.
- 플릿 작업은 재개할 때까지 기다립니다. 각 단계와 화면 복구, 복구 후 재시도 직전에 정지 여부를 확인합니다.
- UDID 없이 재개하면 전체 정지만 풀립니다. 여러 번 재개해도 따로 멈춘 폰은 해당 UDID로 재개할 때까지 기다립니다.
- IFA는 두 경우에 폰을 스스로 멈춥니다. 카톡 전송 결과를 확인하지 못했을 때와, 텍스트 입력이 도중에 끊기거나 입력 결과를 확인하지 못했을 때입니다. 폰 화면에서 실제로 전송·입력됐는지 확인한 뒤 `device_resume`(HTTP는 `/v1/devices/:udid/resume`)으로 재개하세요. UDID 없이 보낸 요청이었다면 모든 폰이 멈추므로 UDID 없이(HTTP는 `default`) 재개합니다.
- UDID 없이 직접 요청한 일시정지는 서버를 다시 시작하면 풀립니다. IFA가 스스로 멈춘 폰은 UDID 지정 여부와 관계없이 재시작 후에도 직접 재개할 때까지 멈춰 있습니다.
- `som-cli.mjs`와 `kakao-send.mjs`도 같은 `IFA_FLEET_STATE_DIR`에서 정지 상태를 확인합니다. `observe`는 정지 중에도 쓸 수 있습니다.
- `som-cli.mjs type`은 정지 상태를 저장할 수 있도록 입력 전에 Fleet 쓰기 잠금을 확보합니다. 서버가 잠금을 갖고 있으면 서버의 `som_type` 또는 `/v1/som/type`을 사용하세요.
- SoM 입력에 쓴 화면 번호는 다시 쓸 수 없습니다. `--observe-after`로 새 번호를 받거나 `observe`를 다시 실행하세요.
- 같은 `IFA_FLEET_STATE_DIR`을 바라보는 `ifa` CLI·스크립트·배치도 실행 중간에 일시정지를 확인해 다음 입력 전에 멈춥니다.

### HTTP API 엔드포인트

```bash
# 1) SoM 관찰
curl -sS -X POST http://127.0.0.1:8787/v1/som/observe \
  -H "Authorization: Bearer $APP_API_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"som":true,"ocr":true}'

# 2) @e4 탭 + 자동 재관찰
curl -sS -X POST http://127.0.0.1:8787/v1/som/tap \
  -H "Authorization: Bearer $APP_API_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"target":"@e4","observeAfter":true,"som":true}'

# 3) 사람 제어 전환 (Face ID / OTP / 직접 조작 시 일시 정지 & 재개)
curl -sS -X POST http://127.0.0.1:8787/v1/devices/default/pause -H "Authorization: Bearer $APP_API_TOKEN" -d '{"reason":"Face ID 인증 중"}'
curl -sS -X POST http://127.0.0.1:8787/v1/devices/default/resume -H "Authorization: Bearer $APP_API_TOKEN" -d '{}'
```

---

## 5. 멀티 아이폰 플릿 / 폰팜 제어 (`fleet-cli.mjs`, `/v1/fleet/*`, MCP `fleet_*`)

여러 대의 아이폰을 동시에 독립 운영합니다.

- **폰별 전용 큐 + 전용 로그 (`~/.local/state/ifa/fleet/logs/<udid>.jsonl`)**: 아이폰마다 작업 줄과 로그가 분리되어 병렬 실행됩니다.
- **장애 격리 (막힌 폰만 자동 정지)**: 특정 폰이 팝업/인증화면/오류로 막히면 **그 폰만 자동 일시정지 + 실패 스크린샷 저장**하고, 나머지 폰은 멈추지 않고 계속 실행됩니다.
- **하이브리드 자동화 (`script` → `vision` 복구 + `verify` 확인)**: 고정 화면은 빠른 QuickJS 스크립트로 실행하고, 화면 변화 시 SoM/비전 복구를 시도하며 마지막 `verify` 단계로 실제 완료를 확인합니다.
- **1대 검증 후 전체 배포 (`canary` → `rollout`)**: 1번 폰에서 `ifa doctor` + 워크플로우 통과 후 발급된 `canaryId`로만 전체 폰에 배포할 수 있습니다.
- **네트워크 IP 유지 감시**: 세션 시작/종료 시 게이트웨이 IP가 바뀌거나 지역이 다르면 해당 폰만 자동 일시정지합니다.

```bash
# 1) 연결된 아이폰 모두 탐색 & 등록 (Rust `ifa devices` 병렬 탐색)
node app-api/fleet-cli.mjs sync

# 2) 실시간 플릿 현황판 보기 (1줄에 1대: free / running / paused)
node app-api/fleet-cli.mjs status

# 3) 1번 폰에서 먼저 검증 (Canary)
node app-api/fleet-cli.mjs canary --device phone-01 --recipe coupang-search --args '{"query":"생수"}'

# 4) 검증 통과한 canaryId로 나머지 아이폰 전체에 동시 배포 (Rollout)
node app-api/fleet-cli.mjs rollout --canary-id <canaryId> --recipe coupang-search --args '{"query":"생수"}' --skip-canary

# 5) 막힌 폰 로그 확인 & 해당 폰만 재개 (retry | skip | abort)
node app-api/fleet-cli.mjs logs phone-02
node app-api/fleet-cli.mjs resume phone-02 --action retry

# (실행 중인 HTTP 서버를 대상으로 제어할 때; APP_API_TOKEN 환경변수 또는 --token 으로 Bearer 전달)
node app-api/fleet-cli.mjs status --server http://127.0.0.1:8787
```

---

## 6. 아이폰 연결 후 화면 셀렉터 보정

앱 버전이나 OS 언어에 따라 접근성 레이블이 다를 수 있습니다. 아이폰을 연결한 뒤:

```bash
ifa devices
ifa read --full
```

출력된 요소의 `label` / `role` / `frame`을 보고 필요하면 `app-api/recipes/*.js`의 셀렉터나 정규식만 조정하면 됩니다.

---

## 7. 테스트 실행

```bash
node --test app-api/test/*.test.mjs
```

---

## 8. 모듈 지도

위 층이 아래 층을 가져다 쓰고, 아래 층은 위 층을 가져오지 않습니다. 같은 층끼리는 순환 없이 쓸 수 있습니다. `test/structure.test.mjs`가 이 규칙과 이 표, 환경변수 표, MCP 툴 이름을 코드와 맞춰 봅니다.

| 층 | 모듈 |
| --- | --- |
| 실행 스크립트 | `server.mjs`, `mcp-server.mjs`, `fleet-cli.mjs`, `som-cli.mjs`, `kakao-send.mjs`, `naverpay.mjs` |
| 표면 | `lib/http.mjs`, `lib/app-services.mjs`, `lib/mcp.mjs`, `lib/http-fleet.mjs`, `lib/http-auth.mjs`, `lib/http-som.mjs` |
| 서비스 | `lib/fleet.mjs`, `lib/fleet-registry.mjs`, `lib/fleet-state.mjs`, `lib/fleet-status.mjs`, `lib/fleet-worker.mjs`, `lib/fleet-rollout.mjs`, `lib/fleet-workflow.mjs`, `lib/fleet-store.mjs`, `lib/fleet-job-state.mjs`, `lib/queue.mjs`, `lib/confirmations.mjs`, `lib/pause.mjs`, `lib/fallback.mjs`, `lib/som-controller.mjs`, `lib/som.mjs`, `lib/som-render.mjs`, `lib/som-vision.mjs` |
| 바닥 | `lib/ifa-runner.mjs`, `lib/settings.mjs` |
