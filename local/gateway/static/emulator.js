const state = {
  ws: null,
  ota: null,
  sessionId: null,
  phase: 'idle',
  deviceId: 'browser-stackchan',
  clientId: 'emulator-client',
  ledColor: '#ff6a3d',
  yaw: 0,
  pitch: 0,
  volume: 60,
  ttsFrames: [],
  lastSnapshotDataUrl: '',
  cameraStream: null,
  micStream: null,
  micSource: null,
  audioContext: null,
  processor: null,
  micChunks: [],
  micFlushInFlight: false,
  micListenActive: false,
  micFlushTimer: null,
  micVoiceSeen: false,
  micLastVoiceAt: 0,
  micStartedAt: 0,
  micStopping: false,
  pollHandle: null,
};

const MIC_VOICE_RMS_THRESHOLD = 0.015;
const MIC_AUTO_STOP_SILENCE_MS = 900;
const MIC_AUTO_STOP_MAX_MS = 15000;

const els = {};

document.addEventListener('DOMContentLoaded', () => {
  bindElements();
  initDefaults();
  bindEvents();
  renderFace();
  renderPhase('idle');
  refreshSessions().catch(() => {});
});

function bindElements() {
  [
    'otaUrl',
    'deviceId',
    'clientId',
    'connectButton',
    'disconnectButton',
    'refreshSessionButton',
    'sendTextButton',
    'textInput',
    'micStartButton',
    'micStopButton',
    'cameraStartButton',
    'cameraStopButton',
    'snapshotButton',
    'conversationBubbles',
    'connectionPill',
    'phasePill',
    'sessionPill',
    'wsUrlValue',
    'tokenValue',
    'sessionValue',
    'sttState',
    'llmState',
    'ttsState',
    'deviceTools',
    'externalTools',
    'logList',
    'cameraPreview',
    'snapshotImage',
    'snapshotCanvas',
    'stackchanHead',
    'ledValue',
    'yawValue',
    'pitchValue',
  ].forEach((id) => {
    els[id] = document.getElementById(id);
  });
}

function initDefaults() {
  els.otaUrl.value = `${window.location.origin}/ota`;
  els.deviceId.value = state.deviceId;
  els.clientId.value = state.clientId;
}

function bindEvents() {
  els.connectButton.addEventListener('click', connectEmulator);
  els.disconnectButton.addEventListener('click', disconnectEmulator);
  els.refreshSessionButton.addEventListener('click', () => refreshSessionDetail().catch(reportError));
  els.sendTextButton.addEventListener('click', sendTextTurn);
  els.micStartButton.addEventListener('click', startMicCapture);
  els.micStopButton.addEventListener('click', stopMicCapture);
  els.cameraStartButton.addEventListener('click', startCameraPreview);
  els.cameraStopButton.addEventListener('click', stopCameraPreview);
  els.snapshotButton.addEventListener('click', captureSnapshot);
}

async function connectEmulator() {
  if (state.ws && state.ws.readyState <= 1) {
    return;
  }

  try {
    state.deviceId = els.deviceId.value.trim() || 'browser-stackchan';
    state.clientId = els.clientId.value.trim() || 'emulator-client';
    const otaUrl = els.otaUrl.value.trim();
    const ota = await fetchJson(otaUrl, {
      headers: {
        'Device-Id': state.deviceId,
        'Client-Id': state.clientId,
      },
    });
    state.ota = ota;
    els.wsUrlValue.textContent = ota.websocket?.url || '-';
    els.tokenValue.textContent = ota.websocket?.token || '-';

    const wsUrl = new URL(ota.websocket.url, window.location.origin);
    wsUrl.searchParams.set('device_id', state.deviceId);
    wsUrl.searchParams.set('client_id', state.clientId);
    wsUrl.searchParams.set('protocol_version', String(ota.websocket.version || 1));

    state.ws = new WebSocket(wsUrl);
    state.ws.binaryType = 'arraybuffer';
    state.ws.addEventListener('open', onWsOpen);
    state.ws.addEventListener('message', onWsMessage);
    state.ws.addEventListener('close', onWsClose);
    state.ws.addEventListener('error', () => addLog('WebSocket error', { ws: wsUrl.toString() }));
    setConnectionLabel('接続中');
  } catch (error) {
    reportError(error);
  }
}

function disconnectEmulator() {
  if (state.ws) {
    state.ws.close();
  }
  if (state.pollHandle) {
    clearInterval(state.pollHandle);
    state.pollHandle = null;
  }
  renderPhase('idle');
}

function onWsOpen() {
  addLog('WebSocket connected', {
    device_id: state.deviceId,
    client_id: state.clientId,
  });
  sendJson({
    type: 'hello',
    version: 1,
    transport: 'websocket',
    features: { mcp: true, vision: true },
    audio_params: {
      format: 'opus',
      sample_rate: 16000,
      channels: 1,
      frame_duration: 60,
    },
  });
}

async function onWsMessage(event) {
  if (typeof event.data === 'string') {
    const payload = JSON.parse(event.data);
    if (payload.type === 'hello') {
      state.sessionId = payload.session_id;
      els.sessionValue.textContent = state.sessionId;
      els.sessionPill.textContent = `session: ${state.sessionId}`;
      setConnectionLabel('接続済み');
      renderPhase('connected');
      addLog('hello', payload);
      await refreshSessionDetail();
      if (!state.pollHandle) {
        state.pollHandle = setInterval(() => {
          refreshSessionDetail().catch(() => {});
        }, 1200);
      }
      return;
    }

    if (payload.type === 'mcp') {
      addLog(`MCP ${payload.payload?.method || 'result'}`, payload);
      await handleMcp(payload);
      return;
    }

    if (payload.type === 'stt') {
      els.sttState.textContent = payload.text || '-';
      if (payload.state === 'partial') {
        renderPhase('listening');
      } else {
        appendBubble('user', payload.text || '(empty)');
      }
      addLog('STT', payload);
      return;
    }

    if (payload.type === 'llm') {
      els.llmState.textContent = payload.text || '-';
      appendBubble('assistant', payload.text || '(empty)');
      addLog('LLM', payload);
      return;
    }

    if (payload.type === 'tts') {
      els.ttsState.textContent = payload.state || '-';
      renderPhase(payload.state === 'start' ? 'speaking' : 'connected');
      addLog('TTS state', payload);
      if (payload.state === 'start') {
        state.ttsFrames = [];
      }
      if (payload.state === 'stop' && state.ttsFrames.length > 0) {
        await playTtsFrames();
      }
      return;
    }

    addLog(`JSON ${payload.type || 'message'}`, payload);
    return;
  }

  state.ttsFrames.push(toBase64(event.data));
}

function onWsClose() {
  setConnectionLabel('切断');
  renderPhase('idle');
  state.sessionId = null;
  els.sessionValue.textContent = '-';
  els.sessionPill.textContent = 'session: -';
  if (state.pollHandle) {
    clearInterval(state.pollHandle);
    state.pollHandle = null;
  }
  addLog('WebSocket closed');
}

async function handleMcp(message) {
  const payload = message.payload || {};
  const method = payload.method;
  if (method === 'initialize') {
    sendJson({
      session_id: state.sessionId,
      type: 'mcp',
      payload: {
        jsonrpc: '2.0',
        id: payload.id,
        result: {
          protocolVersion: '2024-11-05',
          capabilities: { tools: {} },
          serverInfo: { name: 'stackchan-web-emulator', version: '0.1.0' },
        },
      },
    });
    return;
  }

  if (method === 'tools/list') {
    sendJson({
      session_id: state.sessionId,
      type: 'mcp',
      payload: {
        jsonrpc: '2.0',
        id: payload.id,
        result: {
          tools: localDeviceTools(),
        },
      },
    });
    return;
  }

  if (method === 'tools/call') {
    const name = payload.params?.name;
    const args = payload.params?.arguments || {};
    let text = 'ok';
    try {
      text = executeLocalTool(name, args);
      await refreshSessionDetail();
      sendJson({
        session_id: state.sessionId,
        type: 'mcp',
        payload: {
          jsonrpc: '2.0',
          id: payload.id,
          result: {
            content: [{ type: 'text', text }],
            isError: false,
          },
        },
      });
    } catch (error) {
      sendJson({
        session_id: state.sessionId,
        type: 'mcp',
        payload: {
          jsonrpc: '2.0',
          id: payload.id,
          error: {
            code: -32000,
            message: String(error),
          },
        },
      });
    }
  }
}

function localDeviceTools() {
  return [
    {
      name: 'self.robot.get_head_angles',
      description: '現在の head yaw / pitch を返します。',
      inputSchema: { type: 'object', properties: {} },
    },
    {
      name: 'self.robot.set_head_angles',
      description: '簡易 head angle 表示を変更します。',
      inputSchema: {
        type: 'object',
        properties: {
          yaw: { type: 'number' },
          pitch: { type: 'number' },
        },
      },
    },
    {
      name: 'self.robot.set_led_color',
      description: 'LED 色表示を変更します。',
      inputSchema: {
        type: 'object',
        properties: {
          color: { type: 'string' },
        },
        required: ['color'],
      },
    },
    {
      name: 'self.camera.take_photo',
      description: '現在の browser snapshot を撮ったことにします。',
      inputSchema: { type: 'object', properties: {} },
    },
    {
      name: 'self.audio_speaker.set_volume',
      description: '音量表示だけ更新します。',
      inputSchema: {
        type: 'object',
        properties: {
          volume: { type: 'number' },
        },
      },
    },
  ];
}

function executeLocalTool(name, args) {
  if (name === 'self.robot.get_head_angles') {
    return JSON.stringify({ yaw: state.yaw, pitch: state.pitch });
  }

  if (name === 'self.robot.set_head_angles') {
    state.yaw = Number(args.yaw || 0);
    state.pitch = Number(args.pitch || 0);
    renderFace();
    return `head angles updated: yaw=${state.yaw}, pitch=${state.pitch}`;
  }

  if (name === 'self.robot.set_led_color') {
    state.ledColor = String(args.color || '#ff6a3d');
    renderFace();
    return `LED color set to ${state.ledColor}`;
  }

  if (name === 'self.camera.take_photo') {
    if (!state.lastSnapshotDataUrl) {
      captureSnapshot();
    }
    return state.lastSnapshotDataUrl
      ? 'snapshot captured from browser camera preview'
      : 'camera preview is not active';
  }

  if (name === 'self.audio_speaker.set_volume') {
    state.volume = Number(args.volume || state.volume);
    return `volume updated to ${state.volume}`;
  }

  throw new Error(`unsupported local tool: ${name}`);
}

async function refreshSessions() {
  const sessions = await fetchJson('/api/emulator/sessions');
  if (!state.sessionId && sessions.length > 0) {
    addLog('Active sessions', sessions);
  }
}

async function refreshSessionDetail() {
  if (!state.sessionId) return;
  const detail = await fetchJson(`/api/emulator/sessions/${state.sessionId}`);
  renderToolList(els.deviceTools, detail.device_tools);
  renderToolList(els.externalTools, detail.external_tools);
}

async function sendTextTurn() {
  if (!state.sessionId) {
    addLog('Text turn skipped', { reason: 'session not connected' });
    return;
  }

  const text = els.textInput.value.trim();
  if (!text) return;

  appendBubble('user', text);
  const response = await fetchJson(`/api/emulator/sessions/${state.sessionId}/text-turn`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ text }),
  });
  els.sttState.textContent = response.transcript;
  els.llmState.textContent = response.assistant_text;
  appendBubble('assistant', response.assistant_text);
  playWavBase64(response.audio_wav_base64);
  renderPhase('speaking');
  window.setTimeout(() => renderPhase('connected'), 900);
  addLog('Text turn', response);
  els.textInput.value = '';
}

async function startMicCapture() {
  if (state.micStream) return;
  if (!state.sessionId || !state.ws || state.ws.readyState !== WebSocket.OPEN) {
    addLog('Mic capture skipped', { reason: 'session not connected' });
    return;
  }

  state.micChunks = [];
  state.micFlushInFlight = false;
  state.micListenActive = true;
  state.micVoiceSeen = false;
  state.micLastVoiceAt = 0;
  state.micStartedAt = Date.now();
  state.micStopping = false;
  state.micStream = await navigator.mediaDevices.getUserMedia({ audio: true });
  state.audioContext = new AudioContext();
  await state.audioContext.resume();
  state.micSource = state.audioContext.createMediaStreamSource(state.micStream);
  state.processor = state.audioContext.createScriptProcessor(4096, 1, 1);
  state.processor.onaudioprocess = (event) => {
    const chunk = new Float32Array(event.inputBuffer.getChannelData(0));
    const rms = chunkRms(chunk);
    if (rms >= MIC_VOICE_RMS_THRESHOLD) {
      state.micVoiceSeen = true;
      state.micLastVoiceAt = Date.now();
    }
    state.micChunks.push(chunk);
    if (pendingMicSamples() >= 3072) {
      void flushMicChunks();
    }
  };
  state.micSource.connect(state.processor);
  state.processor.connect(state.audioContext.destination);
  state.micFlushTimer = window.setInterval(() => {
    void flushMicChunks();
    if (!state.micListenActive || state.micStopping) return;

    const now = Date.now();
    if (state.micVoiceSeen && state.micLastVoiceAt > 0 && now - state.micLastVoiceAt >= MIC_AUTO_STOP_SILENCE_MS) {
      els.sttState.textContent = 'silence detected...';
      addLog('Mic auto stop', { reason: 'silence', silence_ms: now - state.micLastVoiceAt });
      void stopMicCapture('auto_silence');
      return;
    }

    if (now - state.micStartedAt >= MIC_AUTO_STOP_MAX_MS) {
      els.sttState.textContent = 'max turn reached...';
      addLog('Mic auto stop', { reason: 'max_duration', duration_ms: now - state.micStartedAt });
      void stopMicCapture('auto_timeout');
    }
  }, 180);
  sendJson({ type: 'listen', state: 'start', mode: 'manual' });
  els.sttState.textContent = 'listening... 音声待ち';
  renderPhase('listening');
  addLog('Mic capture started');
}

async function stopMicCapture(reason = 'manual') {
  if (!state.micStream || !state.sessionId || !state.ws || state.micStopping) return;
  state.micStopping = true;
  state.micListenActive = false;
  await flushMicChunks(true);
  sendJson({ type: 'listen', state: 'stop', mode: 'manual' });
  els.sttState.textContent = 'transcribing...';
  teardownMic();
  renderPhase('connected');
  addLog('Mic turn sent', { reason });
}

function teardownMic() {
  if (state.micFlushTimer) {
    clearInterval(state.micFlushTimer);
    state.micFlushTimer = null;
  }
  state.processor?.disconnect();
  state.micSource?.disconnect();
  state.micStream?.getTracks().forEach((track) => track.stop());
  state.audioContext?.close();
  state.processor = null;
  state.micSource = null;
  state.micStream = null;
  state.audioContext = null;
  state.micChunks = [];
  state.micFlushInFlight = false;
  state.micListenActive = false;
  state.micVoiceSeen = false;
  state.micLastVoiceAt = 0;
  state.micStartedAt = 0;
  state.micStopping = false;
}

function pendingMicSamples() {
  return state.micChunks.reduce((sum, chunk) => sum + chunk.length, 0);
}

async function flushMicChunks(force = false) {
  if (state.micFlushInFlight) return;
  if (!force && pendingMicSamples() < 1024) return;
  if (!state.audioContext || !state.ws || state.ws.readyState !== WebSocket.OPEN) return;

  state.micFlushInFlight = true;
  try {
    while (pendingMicSamples() > 0) {
      const pcmFloat = flattenFloat32(state.micChunks);
      state.micChunks = [];
      if (!pcmFloat.length) break;

      const downsampled = downsampleTo16k(pcmFloat, state.audioContext.sampleRate);
      const pcm16 = floatTo16BitPCM(downsampled);
      const encoded = await fetch('/api/emulator/audio/encode?sample_rate=16000&channels=1&frame_ms=60', {
        method: 'POST',
        headers: { 'Content-Type': 'application/octet-stream' },
        body: pcm16.buffer,
      });
      if (!encoded.ok) {
        throw new Error(await encoded.text());
      }
      const data = await encoded.json();
      for (const frame of data.frames) {
        state.ws.send(base64ToArrayBuffer(frame));
      }
      if (data.frames.length > 0 && state.phase === 'listening' && els.sttState.textContent.startsWith('listening')) {
        els.sttState.textContent = 'listening... 音声送信中';
      }

      if (!force) break;
    }
  } finally {
    state.micFlushInFlight = false;
    if (pendingMicSamples() >= 4096 && state.micListenActive) {
      void flushMicChunks();
    }
  }
}

async function playTtsFrames() {
  const decode = await fetch('/api/emulator/audio/decode', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      frames: state.ttsFrames,
      sample_rate: Number(state.ota?.websocket?.sample_rate || 24000) || 24000,
      channels: 1,
      frame_ms: 60,
    }),
  });
  if (!decode.ok) {
    throw new Error(await decode.text());
  }
  const blob = await decode.blob();
  playBlob(blob);
  state.ttsFrames = [];
}

async function startCameraPreview() {
  if (state.cameraStream) return;
  state.cameraStream = await navigator.mediaDevices.getUserMedia({ video: true, audio: false });
  els.cameraPreview.srcObject = state.cameraStream;
  addLog('Camera preview started');
}

function stopCameraPreview() {
  state.cameraStream?.getTracks().forEach((track) => track.stop());
  state.cameraStream = null;
  els.cameraPreview.srcObject = null;
  addLog('Camera preview stopped');
}

function captureSnapshot() {
  if (!state.cameraStream) {
    addLog('Snapshot skipped', { reason: 'camera not active' });
    return;
  }
  const canvas = els.snapshotCanvas;
  const video = els.cameraPreview;
  canvas.width = video.videoWidth || 640;
  canvas.height = video.videoHeight || 480;
  const ctx = canvas.getContext('2d');
  ctx.drawImage(video, 0, 0, canvas.width, canvas.height);
  state.lastSnapshotDataUrl = canvas.toDataURL('image/jpeg', 0.9);
  els.snapshotImage.src = state.lastSnapshotDataUrl;
  addLog('Snapshot captured');
}

function renderToolList(root, tools) {
  root.innerHTML = '';
  if (!tools || tools.length === 0) {
    root.innerHTML = '<p class="empty">まだありません。</p>';
    return;
  }

  for (const tool of tools) {
    const card = document.createElement('article');
    card.className = 'tool-card';
    const textareaValue = JSON.stringify(exampleArguments(tool.parameters), null, 2);
    card.innerHTML = `
      <small>${tool.source}</small>
      <h4>${escapeHtml(tool.name)}</h4>
      <p>${escapeHtml(tool.description || '説明なし')}</p>
      <textarea>${escapeHtml(textareaValue)}</textarea>
      <button class="primary">手動実行</button>
      <pre>${escapeHtml(JSON.stringify(tool.parameters, null, 2))}</pre>
    `;

    const button = card.querySelector('button');
    const textarea = card.querySelector('textarea');
    button.addEventListener('click', async () => {
      if (!state.sessionId) return;
      const argumentsValue = JSON.parse(textarea.value || '{}');
      const result = await fetchJson(`/api/emulator/sessions/${state.sessionId}/tools/call`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          name: tool.name,
          arguments: argumentsValue,
        }),
      });
      addLog(`Manual tool call: ${tool.name}`, result);
      if (tool.name === 'self.robot.set_led_color' || tool.name === 'self.robot.set_head_angles') {
        await refreshSessionDetail();
      }
    });
    root.appendChild(card);
  }
}

function exampleArguments(schema) {
  const properties = schema?.properties || {};
  const example = {};
  for (const [key, value] of Object.entries(properties)) {
    if (value.type === 'string') example[key] = key.includes('color') ? '#ff6a3d' : '';
    else if (value.type === 'number' || value.type === 'integer') example[key] = 0;
    else if (value.type === 'boolean') example[key] = false;
    else example[key] = {};
  }
  return example;
}

function renderFace() {
  els.ledValue.textContent = state.ledColor;
  els.ledValue.style.color = state.ledColor;
  els.yawValue.textContent = String(state.yaw);
  els.pitchValue.textContent = String(state.pitch);
  const rotateY = Math.max(-18, Math.min(18, Number(state.yaw)));
  const rotateX = Math.max(-14, Math.min(14, Number(state.pitch)));
  els.stackchanHead.style.transform = `perspective(900px) rotateX(${6 - rotateX * 0.2}deg) rotateY(${rotateY * 0.35}deg)`;
}

function renderPhase(phase) {
  state.phase = phase;
  els.phasePill.textContent = phase;
  els.stackchanHead.parentElement.classList.remove('is-listening', 'is-speaking');
  if (phase === 'listening') {
    els.stackchanHead.parentElement.classList.add('is-listening');
  }
  if (phase === 'speaking') {
    els.stackchanHead.parentElement.classList.add('is-speaking');
  }
}

function setConnectionLabel(text) {
  els.connectionPill.textContent = text;
}

function appendBubble(role, text) {
  const article = document.createElement('article');
  article.className = `bubble ${role}`;
  article.innerHTML = `
    <span class="bubble-label">${role}</span>
    <p>${escapeHtml(text)}</p>
  `;
  els.conversationBubbles.appendChild(article);
  els.conversationBubbles.scrollTop = els.conversationBubbles.scrollHeight;
}

function addLog(summary, payload) {
  const item = document.createElement('details');
  item.className = 'log-item';
  const time = new Date().toLocaleTimeString();
  const detail = payload ? `<pre>${escapeHtml(JSON.stringify(payload, null, 2))}</pre>` : '';
  item.innerHTML = `<summary><time>${time}</time>${escapeHtml(summary)}</summary>${detail}`;
  els.logList.prepend(item);
}

function sendJson(payload) {
  state.ws?.send(JSON.stringify(payload));
}

async function fetchJson(url, options) {
  const response = await fetch(url, options);
  if (!response.ok) {
    throw new Error(await response.text());
  }
  return response.json();
}

function reportError(error) {
  console.error(error);
  addLog('Error', { message: String(error) });
}

function flattenFloat32(chunks) {
  const total = chunks.reduce((sum, chunk) => sum + chunk.length, 0);
  const merged = new Float32Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    merged.set(chunk, offset);
    offset += chunk.length;
  }
  return merged;
}

function chunkRms(chunk) {
  if (!chunk.length) return 0;
  let sum = 0;
  for (let i = 0; i < chunk.length; i += 1) {
    sum += chunk[i] * chunk[i];
  }
  return Math.sqrt(sum / chunk.length);
}

function downsampleTo16k(samples, sampleRate) {
  if (sampleRate === 16000) return samples;
  const ratio = sampleRate / 16000;
  const outputLength = Math.floor(samples.length / ratio);
  const output = new Float32Array(outputLength);
  for (let i = 0; i < outputLength; i += 1) {
    const start = Math.floor(i * ratio);
    const end = Math.min(Math.floor((i + 1) * ratio), samples.length);
    let sum = 0;
    for (let j = start; j < end; j += 1) sum += samples[j];
    output[i] = sum / Math.max(1, end - start);
  }
  return output;
}

function floatTo16BitPCM(float32) {
  const pcm = new Int16Array(float32.length);
  for (let i = 0; i < float32.length; i += 1) {
    const s = Math.max(-1, Math.min(1, float32[i]));
    pcm[i] = s < 0 ? s * 0x8000 : s * 0x7fff;
  }
  return pcm;
}

function toBase64(arrayBuffer) {
  const bytes = new Uint8Array(arrayBuffer);
  let binary = '';
  bytes.forEach((byte) => {
    binary += String.fromCharCode(byte);
  });
  return window.btoa(binary);
}

function base64ToArrayBuffer(value) {
  const binary = window.atob(value);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes.buffer;
}

function playWavBase64(value) {
  playBlob(base64ToBlob(value, 'audio/wav'));
}

function playBlob(blob) {
  const url = URL.createObjectURL(blob);
  const audio = new Audio(url);
  audio.play().catch((error) => addLog('Audio play error', { message: String(error) }));
  audio.addEventListener('ended', () => URL.revokeObjectURL(url), { once: true });
}

function base64ToBlob(value, type) {
  return new Blob([base64ToArrayBuffer(value)], { type });
}

function escapeHtml(value) {
  return String(value)
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&#39;');
}
