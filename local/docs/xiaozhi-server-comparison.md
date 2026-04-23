# `xiaozhi-esp32-server` 比較メモ

## 目的

`/Users/yykt/src/refs/xiaozhi-esp32-server` を観察し、StackChan 向けにこちらが作っている `local/` 基盤と比較する。  
この文書では、相手の実装が持つ機能を棚卸しし、以下の3分類で判断する。

- `v1 必須`: StackChan をローカル backend だけで会話させるために必要
- `後回し`: 将来あると強いが、v1 の成立条件ではない
- `スコープ外`: 今回の `local/` の目的から外す

## 前提

- こちらの `local/` は `Rust gateway + Swift speech sidecar + oMLX + Mosquitto` を中心に、**単一 macOS ホストで StackChan をローカル会話させる** のが目的
- `xiaozhi-esp32-server` は **単なる protocol server ではなく、Python/Java/Vue/uni-app を含む統合 backend 製品** として設計されている
- そのため、相手側の「全部入り」をそのまま追うとスコープが大きすぎる

## 相手側の全体像

観察した限り、`xiaozhi-esp32-server` は大きく4コンポーネントある。

- `main/xiaozhi-server`: Python 本体。WebSocket/HTTP、音声処理、LLM、tools、memory、MCP、plugin を担当
- `main/manager-api`: Java/Spring Boot。DB、認証、device/agent/model 設定、OTA 管理を担当
- `main/manager-web`: Vue 管理画面
- `main/manager-mobile`: uni-app 管理画面

README でも、これは `MQTT+UDP`, `WebSocket`, `MCP access point`, `voiceprint`, `knowledge base` を含む backend 一式と説明されている。  
参照:

- `README_en.md`
- `main/README_en.md`
- `docs/Deployment.md`
- `docs/Deployment_all.md`

## 比較表

| 領域 | `xiaozhi-esp32-server` の実装 | こちらの `local/` で必要か | 判断 | 理由 |
| --- | --- | --- | --- | --- |
| OTA 設定配布 | あり。`/xiaozhi/ota/` で `websocket` または `mqtt` を下ろし、vision URL や firmware download URL も返す | 必要 | `v1 必須` | StackChan/Xiaozhi を公式フローでローカルへ向ける入口だから |
| WebSocket transport | あり。`WebSocketServer` が本体の音声対話入口 | 必要 | `v1 必須` | まず最小構成で StackChan を喋らせるための主経路 |
| MQTT+UDP transport | あり。README と `ota_handler.py` で gateway 前提。専用 integration doc あり | 必要 | `v1 必須` | firmware 互換を保つなら最終的に必要。すでにこちらでも実装着手済み |
| HTTP 補助 API | あり。OTA、vision explain、download など | 必要 | `v1 必須` | OTA と vision URL 供給に必要 |
| VAD | あり。voice pipeline の中核。README でも明示 | 必要 | `後回し` | 会話品質と遅延には重要だが、現状は turn-based でも会話成立はできる |
| streaming ASR | あり。README と performance tester で streaming 前提 | 必要 | `後回し` | 原作寄りには必要。ただし v1 は final transcript だけでも成立する |
| streaming TTS | あり。README でも streaming config を重視 | 必要 | `v1 必須` | 体感品質に直結。こちらでも device 向け streaming は実装済み |
| STT/TTS provider 抽象化 | あり。`core/providers/asr`, `tts`, `vad` | 必要 | `v1 必須` | こちらでは `speech sidecar` が同等責務を負う |
| LLM provider 抽象化 | あり。OpenAI, Ollama, HomeAssistant 等 | 必要 | `v1 必須` | こちらでは `oMLX` を主 backend として固定するが、gateway から呼ぶ層は必要 |
| Vision/VLLM | あり。vision explain endpoint, multimodal integration docs | 条件付き | `後回し` | StackChan カメラ説明をやりたければ必要。音声会話の成立には必須ではない |
| Intent layer | あり。`function_call`, `intent_llm`, `nointent` | 必要 | `v1 必須` | device tool や external MCP を呼ぶなら、少なくとも tool calling の判断層は必要 |
| Tool manager | あり。`unified_tool_manager.py` で各種 tool executor を統合 | 必要 | `v1 必須` | こちらの gateway でも統一 tool routing は必要 |
| Device IoT tools | あり。`device_iot` | 条件付き | `後回し` | StackChan 固有の制御は device MCP 側で足りる可能性が高い |
| Device-side MCP client | あり。`device_mcp` 系 | 必要 | `v1 必須` | StackChan の head/LED/reminder/camera を backend から呼ぶために必要 |
| Server-side MCP client | あり。`server_mcp` は `.mcp_server_settings.json` から外部 MCP を読む | 必要 | `v1 必須` | Home Assistant や外部 MCP を束ねるには必要 |
| MCP endpoint | あり。`mcp_endpoint` docs と handler 群あり | 条件付き | `後回し` | 外部プロセスに「小智向け接入点」を提供する機構。最初は backend 内 registry だけでも進められる |
| Plugin system | あり。`plugins_func` と `server_plugins` | 条件付き | `後回し` | 天気、ニュース、音楽などを増やすなら便利。会話の成立条件ではない |
| Memory: short-term | あり。`mem_local_short` | 必要 | `v1 必須` | 最低限の会話継続性に必要。重い永続記憶は不要でも短期文脈は欲しい |
| Memory: summarized / external | あり。`mem0ai`, `powermem`, summary 保存 | 条件付き | `後回し` | 品質向上には効くが、v1 のローカル StackChan ではまず過剰 |
| Voiceprint | あり。parallel で ASR と併走 | 不要 | `スコープ外` | 家庭内 1-数台の StackChan ローカル運用には過剰 |
| Knowledge base / RAGFlow | あり | 不要 | `スコープ外` | 今回の目的は会話 backend 置換であって企業向けナレッジ検索ではない |
| Smart console からの command delivery | あり。管理画面から ESP32 に MCP 命令配信 | 不要 | `スコープ外` | 先に LLM 経由の会話操作を成立させるべき |
| manager-api | あり。設定・認証・DB の中核 | 不要 | `スコープ外` | こちらは単一ホスト前提で、v1 は設定ファイルで十分 |
| manager-web | あり。Vue 管理画面 | 不要 | `スコープ外` | 初期段階では不要 |
| manager-mobile | あり。モバイル管理画面 | 不要 | `スコープ外` | 初期段階では不要 |
| MySQL/Redis | あり。全モジュール構成で利用 | 不要 | `スコープ外` | `local/` は単機運用で、まずはファイル設定 + in-memory でよい |
| Multi-user / multi-agent | あり。full module の主眼 | 不要 | `スコープ外` | 今回は単一運用を前提にする |
| OTA firmware bin 配信 | あり。download endpoint と firmware cache あり | 条件付き | `後回し` | 初回は手焼きでよい。運用安定後に追加する |
| 認証・アカウント管理 | あり。JWT, manager-api secret, user/device binding | 不要 | `スコープ外` | LAN 内自己運用では優先度が低い |

## 実コード上の根拠

### 1. protocol / OTA / vision

- `main/xiaozhi-server/app.py`
  - WebSocket 本体
  - OTA HTTP
  - vision explain endpoint
  - `mcp_endpoint` のアドレス整形
- `main/xiaozhi-server/core/api/ota_handler.py`
  - `mqtt_gateway` があれば `mqtt`
  - なければ `websocket`
  - firmware download URL も返せる

### 2. tool / MCP

- `main/xiaozhi-server/core/providers/tools/unified_tool_manager.py`
  - tool executor を統合
  - OpenAI 形式の function description を出す
- `main/xiaozhi-server/core/providers/tools/server_mcp/mcp_manager.py`
  - `data/.mcp_server_settings.json` を読み
  - 複数 MCP server を初期化
  - 全 tool をまとめて tool manager に反映
- `docs/homeassistant-integration.md`
  - Home Assistant の MCP server を `mcp-proxy` 経由で外部 MCP として登録する前提
- `docs/mcp-endpoint-integration.md`
  - XiaoZhi 側の `MCP接入点地址` に対して外部 MCP プロセスをぶら下げる使い方を説明

### 3. memory / intent / plugin

- `main/xiaozhi-server/core/providers/memory/*`
  - `mem_local_short`, `mem0ai`, `powermem`, `nomem`
- `main/xiaozhi-server/core/providers/intent/*`
  - `function_call`, `intent_llm`, `nointent`
- `main/xiaozhi-server/plugins_func/*`
  - 天気、ニュース、音楽などのサーバ内 plugin

### 4. 管理系

- `main/manager-api`
  - Spring Boot + MySQL + Redis
- `main/manager-web`
  - Vue 管理画面
- `main/manager-mobile`
  - uni-app 管理画面

これらは `xinnan-tech` 側では重要だが、こちらの `local/` v1 の主目的からは外す。

## `local/` v1 の採用方針

### 採用する

- OTA 設定配布
- WebSocket transport
- MQTT+UDP transport
- device-side MCP client
- external/server-side MCP client
- unified tool routing
- LLM tool calling
- short-term memory
- streaming TTS

### 後回しにする

- streaming ASR
- VAD/endpointing の本実装
- vision
- MCP endpoint の外向け公開
- plugin system
- firmware bin 配信
- summarized / persistent memory

### やらない

- manager-api / manager-web / manager-mobile
- MySQL / Redis 必須化
- voiceprint
- knowledge base / RAGFlow
- multi-user / multi-agent
- 認証・課金・クラウド運用前提の周辺

## 実務判断

`xiaozhi-esp32-server` を観察して分かるのは、**我々が作るべきものは「小さい xiaozhi-server」であって、「小さい xiaozhi-esp32-server 全体」ではない** ということです。

言い換えると、`local/` が v1 で追うべき中核は次の3本です。

1. `gateway`
   - OTA
   - WebSocket / MQTT+UDP
   - device MCP / external MCP
   - tool routing

2. `speech`
   - STT
   - TTS
   - 将来の VAD / streaming ASR

3. `llm`
   - oMLX
   - tool calling
   - short-term memory

この3本で StackChan の会話体験は成立する。  
それ以外は、相手側では重要でも、こちらでは v1 の成立条件ではない。

## 次の具体タスク

優先順位はこの順でよい。

1. `local/gateway` に device-side MCP client を実装する
2. `local/gateway` に external/server-side MCP registry を実装する
3. tool schema を oMLX/OpenAI tool call に変換する
4. short-term memory を gateway か llm 側に足す
5. speech を streaming ASR + VAD に寄せる

