# StackChan Local AI Stack

`local/` は StackChan fork 向けのローカル AI 基盤です。既存の `firmware/`, `server/`, `app/`, `remote/` とは責務を分離し、macOS 上でローカル OTA / 会話 gateway / speech sidecar / MQTT broker を動かす前提で構成しています。

## Layout

- `gateway/`: Rust 製の Xiaozhi 互換 gateway。OTA API, WebSocket transport, MQTT control, UDP audio を担当します。
- `speech/`: Swift 製の speech sidecar。v1 はローカル HTTP API の枠組みとスタブ実装を持ちます。
- `config/`: 環境変数例と Mosquitto 設定。
- `docs/`: 運用メモ。

比較メモ:

- `xiaozhi-esp32-server` との機能比較とスコープ判断: [xiaozhi-server-comparison.md](/Users/yykt/.codex/worktrees/78b8/StackChan/local/docs/xiaozhi-server-comparison.md)

## v1 の構成

- `gateway` が `/ota` と `/ws` を公開します
- `gateway` は `/`, `/emulator`, `/emulator.css`, `/emulator.js` で Web エミュレータも配信します
- `gateway` の MQTT broker は既定で組み込み `rumqttd` を使います
- `gateway` は speech sidecar と `oMLX` に HTTP で接続します
- `gateway` は `config/mcp_servers.json` から external MCP を読みます
- firmware は `CONFIG_OTA_URL` を `gateway` の `/ota` に向けます

## Toolchain

`local/` は `mise` 前提で toolchain を固定します。特に Rust は **`mise` 経由で実行すること** が重要です。`shiguredo_opus` の `source-build` は `rustc --print sysroot` を使って `llvm-nm` / `llvm-objcopy` を探すため、Homebrew Rust と `rustup` が混在した状態で素の `cargo` を叩くとツール探索がずれやすくなります。

最初に実行するコマンド:

```bash
cd local
mise trust
mise install
mise run setup
mise run check
```

`mise install` で管理ツールチェーンを入れるのが本筋ですが、既存の Homebrew Rust が PATH 上にいる環境でも `mise run setup` は `rustc --print sysroot` を見て `llvm-nm` / `llvm-objcopy` を補完するようにしてあります。

日常的な操作:

```bash
cd local
mise run dev
```

`mise run dev` は `speech` と `gateway` をまとめて起動します。`oMLX` がすでに `127.0.0.1:8888` で起動していればそのまま接続し、まとめて起動したい場合は `OMLX_RUN_CMD` を渡します。

```bash
cd local
OMLX_RUN_CMD='omlx serve --model Qwen/Qwen2.5-3B-Instruct' mise run dev
```

外部 broker として Mosquitto を使いたい場合だけ、`STACKCHAN_MQTT_BROKER_MODE=external` にした上で `mise run broker-run` を使います。

Web エミュレータを触る場合:

```bash
open http://127.0.0.1:8787/
```

エミュレータは browser から `OTA -> WebSocket` の順で接続し、device-side MCP の発見結果や external MCP tool を表示します。マイクは 1 ターン録音を raw Opus frame に変換して送信し、gateway は listen 中に partial STT を返します。TTS は binary frame を `audio/wav` に戻して再生します。

external MCP を使う場合:

```bash
cd local
cp config/mcp_servers.example.json config/mcp_servers.json
```

`config/mcp_servers.json` は Home Assistant などの external MCP server を列挙する JSON 設定です。

## 起動について

通常は `Mosquitto`, `local/speech`, `oMLX`, `local/gateway` を起動して使います。  
ただし `gateway` 自体は依存先より先に起動しても構いません。依存先が後から上がれば、その時点で会話品質や external MCP 機能が有効になります。

詳細は [runtime.md](/Users/yykt/.codex/worktrees/78b8/StackChan/local/docs/runtime.md) を参照してください。
