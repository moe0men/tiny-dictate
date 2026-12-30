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

type Language = "ru" | "en" | "uk";
type OverlayMode = "indicator" | "captions" | "both";
type Corner = "top-left" | "top-right" | "bottom-left" | "bottom-right";
type Phase = "loading" | "idle" | "recording" | "finishing" | "error";

interface Settings {
  language: Language;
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

const PHASE_LABEL: Record<Phase, string> = {
  loading: "Загружаю модель…",
  idle: "Готово",
  recording: "Идёт запись",
  finishing: "Завершаю…",
  error: "Ошибка",
};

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
const cornerSelect = byId<HTMLSelectElement>("corner");
const silenceInput = byId<HTMLInputElement>("silence");
const silenceValue = byId<HTMLOutputElement>("silence-value");
const languageInputs = Array.from(
  document.querySelectorAll<HTMLInputElement>('input[name="language"]'),
);
const overlayInputs = Array.from(
  document.querySelectorAll<HTMLInputElement>('input[name="overlay"]'),
);

let settings: Settings | null = null;
let saveSequence = 0;
let toggling = false;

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

function applySettings(next: Settings): void {
  settings = next;
  for (const input of languageInputs) {
    input.checked = input.value === next.language;
  }
  for (const input of overlayInputs) {
    input.checked = input.value === next.overlay;
  }
  cornerSelect.value = next.corner;
  silenceInput.value = String(next.silence_timeout_secs);
  updateSilenceOutput();
}

async function persist(next: Settings): Promise<void> {
  if (settings && JSON.stringify(next) === JSON.stringify(settings)) {
    return;
  }
  settings = next;
  const sequence = ++saveSequence;
  try {
    const saved = await invoke<Settings>("set_settings", { settings: next });
    if (sequence === saveSequence) {
      applySettings(saved);
      showError(settingsErrorEl, null);
    }
  } catch (error) {
    if (sequence === saveSequence) {
      showError(settingsErrorEl, errorText(error));
    }
  }
}

function withChange(patch: Partial<Settings>): Settings | null {
  if (!settings) {
    return null;
  }
  return { ...settings, ...patch };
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

for (const input of languageInputs) {
  input.addEventListener("change", () => {
    if (input.checked) {
      const next = withChange({ language: input.value as Language });
      if (next) {
        void persist(next);
      }
    }
  });
}

for (const input of overlayInputs) {
  input.addEventListener("change", () => {
    if (input.checked) {
      const next = withChange({ overlay: input.value as OverlayMode });
      if (next) {
        void persist(next);
      }
    }
  });
}

cornerSelect.addEventListener("change", () => {
  const next = withChange({ corner: cornerSelect.value as Corner });
  if (next) {
    void persist(next);
  }
});

silenceInput.addEventListener("input", () => {
  updateSilenceOutput();
});

silenceInput.addEventListener("change", () => {
  const next = withChange({
    silence_timeout_secs: Number(silenceInput.value),
  });
  if (next) {
    void persist(next);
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
  }
}

void bootstrap();
