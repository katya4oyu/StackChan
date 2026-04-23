# Runtime Notes

## Ports

既定値は次の通りです。

- gateway HTTP / WebSocket: `8787`
- gateway Web emulator: `http://127.0.0.1:8787/`
- gateway UDP audio: `8790`
- speech sidecar HTTP: `8788`
- Mosquitto: `1883`
- oMLX: `8888`

## Mosquitto

`local/gateway` は既定で組み込み `rumqttd` を起動します。`Mosquitto` は external broker モードで使う時だけ必要です。

その場合は次のどちらかで起動します。

```bash
cd local
mosquitto -c config/mosquitto/mosquitto.conf
```

または `mise` を使う場合:

```bash
cd local
mise run broker-run
```

## Toolchain Notes

Rust gateway の検証と起動は `local/mise.toml` を経由してください。想定コマンドは次の通りです。

```bash
cd local
mise run dev
mise run doctor
mise run gateway-check
mise run gateway-test
mise run speech-build
```

`mise run dev` は `speech` と `gateway` をまとめて起動します。`oMLX` も同時に起動したい場合は `OMLX_RUN_CMD` を付けます。

```bash
cd local
OMLX_RUN_CMD='omlx serve --model Qwen/Qwen2.5-3B-Instruct' mise run dev
```

`shiguredo_opus` は `source-build` 時に `rustc --print sysroot` 配下の `llvm-nm` / `llvm-objcopy` を参照します。`mise` で Rust を固定しておけば、`rustc`, `cargo`, `rustup component add llvm-tools` の参照先が揃うため、Homebrew Rust 混在時のズレを避けやすくなります。

補助として `mise run setup` は `local/scripts/setup-rust-llvm-tools.sh` を呼び、現在の `rustc` が見る sysroot に `llvm-nm` / `llvm-objcopy` が無ければ、`rustup` 側の `llvm-tools` から補完します。

## External MCP

external MCP を使う場合は `local/config/mcp_servers.example.json` を元に `local/config/mcp_servers.json` を用意します。

- Home Assistant MCP Server の URL
- 認証ヘッダまたは bearer token

をこの JSON に書きます。gateway は起動時にこの設定を読み、利用可能な tool を global registry に取り込みます。

設定ファイルが無い場合でも gateway は起動します。その場合は device-side MCP のみ有効です。

## OTA

StackChan / Xiaozhi の OTA リクエストには `Device-Id` と `Client-Id` ヘッダが含まれます。gateway はそれを利用して `mqtt.client_id` と `mqtt.publish_topic` を組み立てます。

v1 は次の方針です。

- WebSocket transport はそのまま動作させる
- MQTT+UDP transport は単一デバイス前提のローカル運用で成立させる
- MQTT topic は `stackchan/{device_id}` を既定とし、publish と response を同一 topic に寄せる

## Speech Sidecar

`local/speech` は v1 では API と差し替えポイントを先に固定し、スタブ実装で動作させます。

- `POST /v1/audio/transcriptions`
- `POST /v1/audio/speech`
- `GET /health`

WhisperKit / TTSKit を導入する場合は `StackChanSpeech` の `SpeechEngine` 実装を差し替えます。

## oMLX

gateway は OpenAI 互換 `chat/completions` を叩きます。`OMLX_BASE_URL`, `OMLX_API_TOKEN`, `OMLX_MODEL` を合わせてください。

## Web Emulator

`local/gateway` は StackChan 風の簡易 Web エミュレータを同梱しています。用途は次の通りです。

- OTA 取得と WebSocket 接続の確認
- device-side MCP discovery の表示
- external MCP tool の表示と手動実行
- 1 ターンのマイク送信
- listen 中の partial STT 表示
- TTS のブラウザ再生
- カメラプレビューと snapshot の確認

v1 の注意:

- transport は WebSocket のみ
- MQTT+UDP UI は持たない
- カメラは preview / snapshot まで
- text 送信は emulator 内部 API を使う

STT は v1 でも listen 中に partial transcript を返しますが、speech sidecar 自体は streaming endpoint をまだ持っていません。現在は gateway が一定間隔で受信済み Opus を snapshot 転写して `stt state=partial` を返し、`listen stop` 後に `stt state=final -> llm -> tts` へ進みます。
