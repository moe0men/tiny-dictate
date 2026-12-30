import "@fontsource/roboto/cyrillic-400.css";
import "@fontsource/roboto/cyrillic-ext-400.css";
import "@fontsource/roboto/latin-400.css";
import "@fontsource/roboto/cyrillic-500.css";
import "@fontsource/roboto/cyrillic-ext-500.css";
import "@fontsource/roboto/latin-500.css";
import "./styles/tokens.css";
import "./styles/main.css";

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type OverlayMode = "indicator" | "captions" | "both";
type Corner = "top-left" | "top-right" | "bottom-left" | "bottom-right";
type Phase = "loading" | "idle" | "recording" | "finishing" | "error";

interface Settings {
  hotkey: string;
  microphone: string | null;
  overlay: OverlayMode;
  corner: Corner;
  silence_timeout_secs: number;
}

interface AppStatus {
  phase: Phase;
  message: string | null;
  live_typing: boolean;
  hotkey_error: string | null;
}

type HotkeyCapture =
  | { ok: true; value: string }
  | { ok: false; message: string };

const PHASE_LABEL: Record<Phase, string> = {
  loading: "Загружаю модель…",
  idle: "Готово",
  recording: "Идёт запись",
  finishing: "Завершаю…",
  error: "Ошибка",
};

const MODIFIER_CODES = new Set([
  "ControlLeft",
  "ControlRight",
  "ShiftLeft",
  "ShiftRight",
  "AltLeft",
  "AltRight",
  "MetaLeft",
  "MetaRight",
  "OSLeft",
  "OSRight",
  "CapsLock",
]);

function byId<T extends HTMLElement>(id: string): T {
  const element = document.getElementById(id);
  if (!element) {
    throw new Error(`Не найден элемент #${id}`);
  }
  return element as T;
}

const micButton = byId<HTMLButtonElement>("mic-button");
const statusEl = byId<HTMLParagraphElement>("status");
const statusHintEl = byId<HTMLParagraphElement>("status-hint");
const hotkeyErrorEl = byId<HTMLParagraphElement>("hotkey-error");
const actionErrorEl = byId<HTMLParagraphElement>("action-error");
const settingsErrorEl = byId<HTMLParagraphElement>("settings-error");
const microphoneSelect = byId<HTMLSelectElement>("microphone");
const cornerSelect = byId<HTMLSelectElement>("corner");
const silenceInput = byId<HTMLInputElement>("silence");
const silenceValue = byId<HTMLOutputElement>("silence-value");
const hotkeyDisplay = byId<HTMLDivElement>("hotkey-display");
const hotkeyButton = byId<HTMLButtonElement>("hotkey-change");
const hotkeyHint = byId<HTMLParagraphElement>("hotkey-capture-hint");
const overlayInputs = Array.from(
  document.querySelectorAll<HTMLInputElement>('input[name="overlay"]'),
);

let settings: Settings | null = null;
let toggling = false;
let savingSettings = false;
let capturingHotkey = false;

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function showError(element: HTMLElement, message: string | null): void {
  if (message) {
    element.textContent = message;
    element.hidden = false;
  } else {
    element.textContent = "";
    element.hidden = true;
  }
}

function setHotkeyHint(message: string | null, tone: "error" | null = null): void {
  if (message) {
    hotkeyHint.textContent = message;
    hotkeyHint.hidden = false;
    if (tone === "error") {
      hotkeyHint.dataset.tone = "error";
    } else {
      delete hotkeyHint.dataset.tone;
    }
  } else {
    hotkeyHint.textContent = "";
    hotkeyHint.hidden = true;
    delete hotkeyHint.dataset.tone;
  }
}

function updateSilenceOutput(): void {
  const min = Number(silenceInput.min);
  const max = Number(silenceInput.max);
  const value = Number(silenceInput.value);
  const percent = ((value - min) / (max - min)) * 100;
  silenceInput.style.setProperty("--pct", `${percent}%`);
  silenceValue.textContent = `${value} с`;
}

function renderStatus(status: AppStatus): void {
  const busy = status.phase === "loading" || status.phase === "finishing";
  const recording = status.phase === "recording";

  micButton.disabled = busy;
  micButton.dataset.recording = recording ? "true" : "false";
  micButton.setAttribute(
    "aria-label",
    recording ? "Остановить диктовку" : "Начать диктовку",
  );

  statusEl.dataset.phase = status.phase;
  statusEl.textContent = status.message ?? PHASE_LABEL[status.phase];

  if (recording) {
    statusHintEl.textContent = status.live_typing
      ? "Печатаю в активное поле"
      : "Текст появится в буфере обмена";
  } else {
    statusHintEl.textContent = "";
  }

  showError(hotkeyErrorEl, status.hotkey_error);
  if (status.phase !== "error") {
    showError(actionErrorEl, null);
  }
}

function renderHotkeyDisplay(value: string): void {
  const parts = value
    .split("+")
    .map((part) => part.trim())
    .filter(Boolean);

  hotkeyDisplay.replaceChildren();
  parts.forEach((part, index) => {
    if (index > 0) {
      const plus = document.createElement("span");
      plus.setAttribute("aria-hidden", "true");
      plus.textContent = "+";
      hotkeyDisplay.append(plus);
    }
    const key = document.createElement("kbd");
    key.textContent = part;
    hotkeyDisplay.append(key);
  });
  hotkeyDisplay.setAttribute(
    "aria-label",
    `Текущее сочетание: ${parts.join(" + ")}`,
  );
}

function addMicrophoneOption(value: string, label: string): void {
  const option = document.createElement("option");
  option.value = value;
  option.textContent = label;
  microphoneSelect.append(option);
}

function populateMicrophoneOptions(names: string[]): void {
  const current = settings?.microphone ?? null;
  microphoneSelect.replaceChildren();
  addMicrophoneOption("", "Системный по умолчанию");

  const seen = new Set<string>();
  for (const rawName of names) {
    const name = rawName.trim();
    if (!name || seen.has(name)) {
      continue;
    }
    seen.add(name);
    addMicrophoneOption(name, name);
  }
  if (current !== null && !seen.has(current)) {
    addMicrophoneOption(current, `${current} (недоступен)`);
  }
  microphoneSelect.value = current ?? "";
}

function ensureMicrophoneOption(name: string): void {
  const exists = Array.from(microphoneSelect.options).some(
    (option) => option.value === name,
  );
  if (!exists) {
    addMicrophoneOption(name, `${name} (недоступен)`);
  }
}

function updateControlAvailability(): void {
  const locked =
    settings === null || savingSettings || capturingHotkey;
  for (const input of overlayInputs) {
    input.disabled = locked;
  }
  microphoneSelect.disabled = locked;
  cornerSelect.disabled = locked;
  silenceInput.disabled = locked;
  hotkeyButton.disabled = settings === null || savingSettings;
  hotkeyButton.textContent = capturingHotkey ? "Отмена" : "Изменить";
  hotkeyButton.setAttribute(
    "aria-label",
    capturingHotkey
      ? "Отменить изменение горячей клавиши"
      : "Изменить горячую клавишу",
  );
  hotkeyButton.setAttribute("aria-pressed", String(capturingHotkey));
}

function applySettings(next: Settings): void {
  settings = next;
  for (const input of overlayInputs) {
    input.checked = input.value === next.overlay;
  }
  if (next.microphone !== null) {
    ensureMicrophoneOption(next.microphone);
  }
  microphoneSelect.value = next.microphone ?? "";
  cornerSelect.value = next.corner;
  silenceInput.value = String(next.silence_timeout_secs);
  updateSilenceOutput();
  renderHotkeyDisplay(next.hotkey);
  updateControlAvailability();
}

function withChange(patch: Partial<Settings>): Settings | null {
  if (!settings) {
    return null;
  }
  return { ...settings, ...patch };
}

async function saveSettings(next: Settings): Promise<string | null> {
  if (!settings) {
    return "Настройки ещё не загружены.";
  }
  if (savingSettings) {
    return "Дождитесь сохранения предыдущих настроек.";
  }
  if (JSON.stringify(next) === JSON.stringify(settings)) {
    return null;
  }

  const previous = settings;
  savingSettings = true;
  applySettings(next);
  try {
    const saved = await invoke<Settings>("set_settings", { settings: next });
    applySettings(saved);
    return null;
  } catch (error) {
    applySettings(previous);
    return errorText(error);
  } finally {
    savingSettings = false;
    updateControlAvailability();
  }
}

async function persistSetting(next: Settings | null): Promise<void> {
  if (!next) {
    return;
  }
  const error = await saveSettings(next);
  showError(settingsErrorEl, error);
}

function hotkeyFromEvent(event: KeyboardEvent): HotkeyCapture {
  if (!event.ctrlKey && !event.altKey && !event.metaKey) {
    return {
      ok: false,
      message: "Нужен хотя бы один модификатор: Ctrl, Alt или Win.",
    };
  }

  let key: string | null = null;
  const code = event.code;
  if (/^Digit[0-9]$/.test(code)) {
    key = code.slice(5);
  } else if (/^F([1-9]|1[0-2])$/.test(code)) {
    key = code;
  } else if (code === "Space") {
    key = "Space";
  } else if (code === "Tab") {
    key = "Tab";
  } else if (code === "Enter" || code === "NumpadEnter") {
    key = "Enter";
  } else if (event.key.length === 1 && /^[a-zA-Z]$/.test(event.key)) {
    key = event.key.toUpperCase();
  }

  if (key === null) {
    const shown =
      event.key.length === 1 ? event.key.toUpperCase() : event.key;
    return {
      ok: false,
      message: `Клавиша «${shown}» не поддерживается. Доступны A–Z в английской раскладке, 0–9, F1–F12, Space, Enter и Tab.`,
    };
  }

  const parts: string[] = [];
  if (event.ctrlKey) {
    parts.push("Ctrl");
  }
  if (event.altKey) {
    parts.push("Alt");
  }
  if (event.shiftKey) {
    parts.push("Shift");
  }
  if (event.metaKey) {
    parts.push("Win");
  }
  parts.push(key);
  return { ok: true, value: parts.join("+") };
}

function startHotkeyCapture(): void {
  if (!settings || savingSettings || capturingHotkey) {
    return;
  }
  capturingHotkey = true;
  showError(settingsErrorEl, null);
  setHotkeyHint("Нажмите сочетание с Ctrl, Alt или Win. Esc — отмена.");
  updateControlAvailability();
}

function cancelHotkeyCapture(): void {
  if (!capturingHotkey) {
    return;
  }
  capturingHotkey = false;
  setHotkeyHint(null);
  updateControlAvailability();
}

async function submitHotkey(value: string): Promise<void> {
  const next = withChange({ hotkey: value });
  if (!next) {
    return;
  }
  setHotkeyHint("Проверяю сочетание…");
  const error = await saveSettings(next);
  if (error === null) {
    capturingHotkey = false;
    setHotkeyHint(null);
    showError(settingsErrorEl, null);
    updateControlAvailability();
  } else {
    setHotkeyHint(
      `${error} Нажмите другое сочетание или Esc для отмены.`,
      "error",
    );
  }
}

async function toggleDictation(): Promise<void> {
  if (toggling) {
    return;
  }
  toggling = true;
  try {
    await invoke("toggle_dictation");
    showError(actionErrorEl, null);
  } catch (error) {
    showError(actionErrorEl, errorText(error));
  } finally {
    toggling = false;
  }
}

micButton.addEventListener("click", () => {
  void toggleDictation();
});

hotkeyButton.addEventListener("click", () => {
  if (savingSettings) {
    return;
  }
  if (capturingHotkey) {
    cancelHotkeyCapture();
  } else {
    startHotkeyCapture();
  }
});

window.addEventListener(
  "keydown",
  (event) => {
    if (!capturingHotkey) {
      return;
    }
    event.preventDefault();
    event.stopPropagation();

    if (event.code === "Escape" || event.key === "Escape") {
      if (!savingSettings) {
        cancelHotkeyCapture();
      }
      return;
    }
    if (savingSettings || event.repeat) {
      return;
    }
    if (MODIFIER_CODES.has(event.code)) {
      return;
    }

    const captured = hotkeyFromEvent(event);
    if (!captured.ok) {
      setHotkeyHint(captured.message, "error");
      return;
    }
    void submitHotkey(captured.value);
  },
  true,
);

for (const input of overlayInputs) {
  input.addEventListener("change", () => {
    if (input.checked && !savingSettings && !capturingHotkey) {
      void persistSetting(withChange({ overlay: input.value as OverlayMode }));
    }
  });
}

microphoneSelect.addEventListener("change", () => {
  if (!savingSettings && !capturingHotkey) {
    void persistSetting(
      withChange({ microphone: microphoneSelect.value || null }),
    );
  }
});

cornerSelect.addEventListener("change", () => {
  if (!savingSettings && !capturingHotkey) {
    void persistSetting(withChange({ corner: cornerSelect.value as Corner }));
  }
});

silenceInput.addEventListener("input", () => {
  updateSilenceOutput();
});

silenceInput.addEventListener("change", () => {
  if (!savingSettings && !capturingHotkey) {
    void persistSetting(
      withChange({ silence_timeout_secs: Number(silenceInput.value) }),
    );
  }
});

async function bootstrap(): Promise<void> {
  await listen<AppStatus>("dictation:state", (event) => {
    renderStatus(event.payload);
  });
  await listen<Settings>("dictation:settings", (event) => {
    applySettings(event.payload);
  });

  try {
    const [loadedSettings, loadedStatus] = await Promise.all([
      invoke<Settings>("get_settings"),
      invoke<AppStatus>("get_status"),
    ]);
    applySettings(loadedSettings);
    renderStatus(loadedStatus);
  } catch (error) {
    showError(actionErrorEl, errorText(error));
    return;
  }

  try {
    const microphones = await invoke<string[]>("list_microphones");
    populateMicrophoneOptions(microphones);
  } catch (error) {
    populateMicrophoneOptions([]);
    showError(
      settingsErrorEl,
      `Не удалось получить список микрофонов: ${errorText(error)}`,
    );
  }
}

void bootstrap();
