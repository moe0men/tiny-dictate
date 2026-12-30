import "@fontsource/roboto/cyrillic-400.css";
import "@fontsource/roboto/cyrillic-ext-400.css";
import "@fontsource/roboto/latin-400.css";
import "@fontsource/roboto/cyrillic-500.css";
import "@fontsource/roboto/cyrillic-ext-500.css";
import "@fontsource/roboto/latin-500.css";
import "./styles/tokens.css";
import "./styles/tray.css";

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type OverlayMode = "indicator" | "captions" | "both";
type Corner = "top-left" | "top-right" | "bottom-left" | "bottom-right";
type Phase = "loading" | "idle" | "recording" | "finishing" | "error";
type View =
  | "main"
  | "hotkey"
  | "microphone"
  | "overlay"
  | "corner"
  | "silence"
  | "token";
type SubView = Exclude<View, "main">;

type UpdatePhase =
  | "idle"
  | "checking"
  | "available"
  | "downloading"
  | "installing"
  | "uptodate"
  | "needstoken"
  | "error";

interface UpdateState {
  phase: UpdatePhase;
  current_version: string;
  latest_version: string | null;
  progress: number | null;
  message: string | null;
  has_token: boolean;
  portable: boolean;
}

interface Settings {
  hotkey: string;
  microphone: string | null;
  overlay: OverlayMode;
  corner: Corner;
  silence_timeout_secs: number;
  glass_transparency: number;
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

const OVERLAY_LABELS: Record<OverlayMode, string> = {
  indicator: "Индикатор",
  captions: "Текст",
  both: "Индикатор + текст",
};

const CORNER_LABELS: Record<Corner, string> = {
  "top-left": "Сверху слева",
  "top-right": "Сверху справа",
  "bottom-left": "Снизу слева",
  "bottom-right": "Снизу справа",
};

const VIEW_TITLES: Record<SubView, string> = {
  hotkey: "Горячая клавиша",
  microphone: "Микрофон",
  overlay: "Оверлей",
  corner: "Угол экрана",
  silence: "Тишина до остановки",
  token: "Доступ к обновлениям",
};

const VIEW_ORDER: View[] = [
  "main",
  "hotkey",
  "microphone",
  "overlay",
  "corner",
  "silence",
  "token",
];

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

const menu = document.querySelector<HTMLElement>(".menu")!;
const menuContent = byId<HTMLElement>("menu-content");
const menuFooter = byId<HTMLElement>("menu-footer");
const backButton = byId<HTMLButtonElement>("back-button");
const headerIcon = byId<HTMLImageElement>("header-icon");
const headerTitle = byId<HTMLSpanElement>("header-title");
const headerSubtitle = byId<HTMLSpanElement>("header-subtitle");
const errorBanner = byId<HTMLDivElement>("error-banner");
const exitButton = byId<HTMLButtonElement>("exit-button");
const hotkeyDisplay = byId<HTMLDivElement>("hotkey-display");
const hotkeyHint = byId<HTMLParagraphElement>("hotkey-hint");
const microphoneOptions = byId<HTMLDivElement>("microphone-options");
const summaryHotkey = byId<HTMLSpanElement>("summary-hotkey");
const summaryMicrophone = byId<HTMLSpanElement>("summary-microphone");
const summaryOverlay = byId<HTMLSpanElement>("summary-overlay");
const summaryCorner = byId<HTMLSpanElement>("summary-corner");
const summarySilence = byId<HTMLSpanElement>("summary-silence");
const glassSlider = byId<HTMLInputElement>("glass-slider");
const glassValue = byId<HTMLOutputElement>("glass-value");
const updateButton = byId<HTMLButtonElement>("update-button");
const updateLabel = byId<HTMLSpanElement>("update-label");
const updateSummary = byId<HTMLSpanElement>("update-summary");
const updateProgress = byId<HTMLDivElement>("update-progress");
const updateProgressFill = byId<HTMLSpanElement>("update-progress-fill");
const updateNote = byId<HTMLParagraphElement>("update-note");
const tokenInput = byId<HTMLInputElement>("github-token-input");
const tokenHint = byId<HTMLParagraphElement>("token-hint");
const tokenSave = byId<HTMLButtonElement>("token-save");
const tokenClear = byId<HTMLButtonElement>("token-clear");

const viewRoots: Record<View, HTMLElement> = {
  main: byId<HTMLElement>("view-main"),
  hotkey: byId<HTMLElement>("view-hotkey"),
  microphone: byId<HTMLElement>("view-microphone"),
  overlay: byId<HTMLElement>("view-overlay"),
  corner: byId<HTMLElement>("view-corner"),
  silence: byId<HTMLElement>("view-silence"),
  token: byId<HTMLElement>("view-token"),
};

let settings: Settings | null = null;
let lastStatus: AppStatus | null = null;
let localError: string | null = null;
let availableMicrophones: string[] = [];
let activeView: View = "main";
let savingSettings = false;
let updateState: UpdateState | null = null;
let tokenBusy = false;

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function refreshBanner(): void {
  const messages: string[] = [];
  if (lastStatus?.phase === "error" && lastStatus.message) {
    messages.push(lastStatus.message);
  }
  if (lastStatus?.hotkey_error) {
    messages.push(lastStatus.hotkey_error);
  }
  if (localError) {
    messages.push(localError);
  }

  const unique = [...new Set(messages)];
  if (unique.length > 0) {
    errorBanner.textContent = unique.join(" ");
    errorBanner.hidden = false;
  } else {
    errorBanner.textContent = "";
    errorBanner.hidden = true;
  }
}

function setLocalError(message: string | null): void {
  localError = message;
  refreshBanner();
}

function setTokenHint(message: string | null, tone: "error" | null = null): void {
  tokenHint.textContent = message ?? "";
  if (tone === "error") {
    tokenHint.dataset.tone = "error";
  } else {
    delete tokenHint.dataset.tone;
  }
}

function renderUpdate(state: UpdateState | null): void {
  updateState = state;
  updateButton.dataset.tone = "";
  updateButton.title = "";
  updateButton.disabled = false;
  updateNote.hidden = true;
  updateNote.textContent = "";
  updateProgress.hidden = true;
  updateProgressFill.style.width = "0%";

  if (!state) {
    updateLabel.textContent = "Проверить обновление";
    updateSummary.textContent = "";
    return;
  }

  updateButton.title = `Установлена версия ${state.current_version}`;
  switch (state.phase) {
    case "idle":
      updateLabel.textContent = "Проверить обновление";
      updateSummary.textContent = "";
      break;
    case "checking":
      updateLabel.textContent = "Проверяю обновления…";
      updateSummary.textContent = "";
      updateButton.disabled = true;
      break;
    case "available":
      updateLabel.textContent = "Обновиться";
      updateSummary.textContent = state.latest_version
        ? `доступно v${state.latest_version}`
        : "";
      updateButton.dataset.tone = "accent";
      break;
    case "downloading": {
      const progress = Math.min(100, Math.max(0, state.progress ?? 0));
      updateLabel.textContent = "Загрузка обновления…";
      updateSummary.textContent = `${progress}%`;
      updateButton.dataset.tone = "accent";
      updateButton.disabled = true;
      updateProgress.hidden = false;
      updateProgressFill.style.width = `${progress}%`;
      break;
    }
    case "installing":
      updateLabel.textContent = "Устанавливаю обновление…";
      updateSummary.textContent = "";
      updateButton.disabled = true;
      break;
    case "uptodate":
      updateLabel.textContent = "Проверить обновление";
      updateSummary.textContent = "актуально";
      break;
    case "needstoken":
      updateLabel.textContent = "Настроить доступ";
      updateSummary.textContent = "нужен токен";
      updateButton.dataset.tone = "accent";
      break;
    case "error":
      updateLabel.textContent = "Проверить обновление";
      updateSummary.textContent = "ошибка";
      updateButton.dataset.tone = "error";
      break;
  }
  if ((state.phase === "error" || state.phase === "needstoken") && state.message) {
    updateNote.textContent = state.message;
    updateNote.hidden = false;
  }
  tokenClear.disabled = tokenBusy || !state.has_token;
}

function renderStatus(status: AppStatus): void {
  lastStatus = status;
  refreshBanner();
}

function setHotkeyHint(message: string | null, tone: "error" | null = null): void {
  hotkeyHint.textContent = message ?? "";
  if (tone === "error") {
    hotkeyHint.dataset.tone = "error";
  } else {
    delete hotkeyHint.dataset.tone;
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
      plus.className = "plus";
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

function createCheckIcon(): SVGSVGElement {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("class", "check");
  svg.setAttribute("aria-hidden", "true");
  const use = document.createElementNS("http://www.w3.org/2000/svg", "use");
  use.setAttribute("href", "#i-check");
  svg.append(use);
  return svg;
}

function createOption(
  label: string,
  setting: string,
  value: string,
  title = label,
): HTMLButtonElement {
  const button = document.createElement("button");
  button.type = "button";
  button.className = "option";
  button.dataset.setting = setting;
  button.dataset.value = value;
  button.title = title;

  const text = document.createElement("span");
  text.className = "option-label";
  text.textContent = label;
  button.append(text, createCheckIcon());
  return button;
}

function normalizeMicrophones(names: string[]): string[] {
  const seen = new Set<string>();
  const result: string[] = [];
  for (const raw of names) {
    const name = raw.trim();
    if (!name || seen.has(name)) {
      continue;
    }
    seen.add(name);
    result.push(name);
  }
  return result;
}

function updateSelectedOptions(): void {
  if (!settings) {
    return;
  }
  for (const option of document.querySelectorAll<HTMLButtonElement>(
    ".option[data-setting]",
  )) {
    const setting = option.dataset.setting;
    const value = option.dataset.value ?? "";
    let selected = false;
    switch (setting) {
      case "microphone":
        selected = (settings.microphone ?? "") === value;
        break;
      case "overlay":
        selected = settings.overlay === value;
        break;
      case "corner":
        selected = settings.corner === value;
        break;
      case "silence":
        selected = String(settings.silence_timeout_secs) === value;
        break;
      default:
        break;
    }
    option.setAttribute("aria-pressed", String(selected));
  }
}

function rebuildMicrophoneOptions(): void {
  microphoneOptions.replaceChildren();
  microphoneOptions.append(
    createOption("Системный по умолчанию", "microphone", ""),
  );
  for (const name of availableMicrophones) {
    microphoneOptions.append(createOption(name, "microphone", name));
  }

  const current = settings?.microphone ?? null;
  if (current !== null && !availableMicrophones.includes(current)) {
    microphoneOptions.append(
      createOption(`${current} (недоступен)`, "microphone", current),
    );
  }
  updateSelectedOptions();
}

function applySettings(next: Settings): void {
  settings = next;
  summaryHotkey.textContent = next.hotkey.split("+").join(" + ");
  const microphone = next.microphone ?? "Системный по умолчанию";
  summaryMicrophone.textContent = microphone;
  summaryMicrophone.title = microphone;
  summaryOverlay.textContent = OVERLAY_LABELS[next.overlay];
  summaryCorner.textContent = CORNER_LABELS[next.corner];
  summarySilence.textContent = `${next.silence_timeout_secs} с`;
  glassSlider.value = String(next.glass_transparency);
  glassSlider.setAttribute("aria-valuetext", `${next.glass_transparency}%`);
  glassValue.textContent = `${next.glass_transparency}%`;
  renderHotkeyDisplay(next.hotkey);
  updateSelectedOptions();
}

function setSaving(value: boolean): void {
  savingSettings = value;
  backButton.disabled = value;
  menu.setAttribute("aria-busy", String(value));
}

function focusCurrentView(): void {
  if (activeView === "main") {
    viewRoots.main
      .querySelector<HTMLButtonElement>(".menu-row")
      ?.focus({ preventScroll: true });
    return;
  }
  if (activeView === "hotkey") {
    backButton.focus({ preventScroll: true });
    return;
  }
  if (activeView === "token") {
    tokenInput.focus({ preventScroll: true });
    return;
  }

  const options = Array.from(
    viewRoots[activeView].querySelectorAll<HTMLButtonElement>(".option"),
  );
  const selected = options.find(
    (option) => option.getAttribute("aria-pressed") === "true",
  );
  (selected ?? options[0])?.focus({ preventScroll: true });
}

function navigate(view: View, focus = false): void {
  if (savingSettings) {
    return;
  }
  activeView = view;
  for (const name of VIEW_ORDER) {
    viewRoots[name].hidden = name !== view;
  }

  const main = view === "main";
  headerIcon.hidden = !main;
  headerSubtitle.hidden = !main;
  backButton.hidden = main;
  menuFooter.hidden = !main;
  headerTitle.textContent = main ? "TinyDictate" : VIEW_TITLES[view];
  headerSubtitle.textContent = main ? "Настройки" : "";

  if (view === "hotkey") {
    setHotkeyHint("Нажмите новое сочетание. Esc — отмена.");
    renderHotkeyDisplay(settings?.hotkey ?? "");
  } else {
    setHotkeyHint(null);
  }
  if (view === "token") {
    setTokenHint(null);
    tokenClear.disabled = tokenBusy || !(updateState?.has_token ?? false);
  }
  menuContent.scrollTop = 0;
  setLocalError(null);
  if (focus) {
    focusCurrentView();
  }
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
  setSaving(true);
  settings = next;
  applySettings(next);
  try {
    const saved = await invoke<Settings>("set_settings", { settings: next });
    applySettings(saved);
    return null;
  } catch (error) {
    applySettings(previous);
    return errorText(error);
  } finally {
    setSaving(false);
  }
}

function patchFromOption(option: HTMLButtonElement): Partial<Settings> | null {
  const value = option.dataset.value ?? "";
  switch (option.dataset.setting) {
    case "microphone":
      return { microphone: value === "" ? null : value };
    case "overlay":
      return { overlay: value as OverlayMode };
    case "corner":
      return { corner: value as Corner };
    case "silence":
      return { silence_timeout_secs: Number(value) };
    default:
      return null;
  }
}

async function chooseOption(option: HTMLButtonElement): Promise<void> {
  if (!settings || savingSettings) {
    return;
  }
  const patch = patchFromOption(option);
  if (!patch) {
    return;
  }
  const next = { ...settings, ...patch };
  if (JSON.stringify(next) === JSON.stringify(settings)) {
    navigate("main");
    return;
  }

  setLocalError(null);
  const error = await saveSettings(next);
  if (error) {
    setLocalError(error);
    return;
  }
  navigate("main");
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
    const shown = event.key.length === 1 ? event.key.toUpperCase() : event.key;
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

async function submitHotkey(value: string): Promise<void> {
  if (!settings || savingSettings) {
    return;
  }
  const savedSettings = settings;
  const next = { ...settings, hotkey: value };
  if (JSON.stringify(next) === JSON.stringify(savedSettings)) {
    navigate("main");
    return;
  }

  setLocalError(null);
  setHotkeyHint("Проверяю сочетание…");
  const error = await saveSettings(next);
  if (error === null) {
    setHotkeyHint(null);
    navigate("main");
  } else {
    setHotkeyHint(
      `${error} Нажмите другое сочетание или Esc для отмены.`,
      "error",
    );
  }
}

async function refreshAll(): Promise<void> {
  setLocalError(null);
  try {
    const loadedSettings = await invoke<Settings>("get_settings");
    applySettings(loadedSettings);
  } catch (error) {
    setLocalError(errorText(error));
  }

  try {
    const status = await invoke<AppStatus>("get_status");
    renderStatus(status);
  } catch (error) {
    setLocalError(errorText(error));
  }

  try {
    const names = await invoke<string[]>("list_microphones");
    availableMicrophones = normalizeMicrophones(names);
  } catch (error) {
    availableMicrophones = [];
    setLocalError(`Не удалось получить список микрофонов: ${errorText(error)}`);
  }
  rebuildMicrophoneOptions();

  try {
    const state = await invoke<UpdateState>("get_update_state");
    renderUpdate(state);
  } catch (error) {
    setLocalError(errorText(error));
  }
}

async function onTrayOpened(): Promise<void> {
  navigate("main");
  await refreshAll();
}

backButton.addEventListener("click", () => {
  if (!savingSettings) {
    navigate("main", true);
  }
});

exitButton.addEventListener("click", () => {
  void invoke("quit_app").catch((error) => {
    setLocalError(errorText(error));
  });
});

updateButton.addEventListener("click", () => {
  if (!updateState || updateButton.disabled) {
    return;
  }
  setLocalError(null);
  switch (updateState.phase) {
    case "available":
      void invoke("install_update").catch((error) => {
        setLocalError(errorText(error));
      });
      break;
    case "needstoken":
      navigate("token", true);
      break;
    case "idle":
    case "uptodate":
    case "error":
      void invoke("check_for_updates").catch((error) => {
        setLocalError(errorText(error));
      });
      break;
    default:
      break;
  }
});

glassSlider.addEventListener("input", () => {
  glassSlider.setAttribute("aria-valuetext", `${glassSlider.value}%`);
  glassValue.textContent = `${glassSlider.value}%`;
});

glassSlider.addEventListener("change", () => {
  void saveGlassTransparency();
});

async function saveGlassTransparency(): Promise<void> {
  if (!settings || savingSettings) {
    return;
  }
  const value = Number(glassSlider.value);
  if (!Number.isFinite(value) || value === settings.glass_transparency) {
    return;
  }
  setLocalError(null);
  const error = await saveSettings({ ...settings, glass_transparency: value });
  if (error) {
    setLocalError(error);
  }
}

async function saveGithubToken(): Promise<void> {
  if (tokenBusy) {
    return;
  }
  const token = tokenInput.value.trim();
  if (!token) {
    setTokenHint("Введите токен GitHub.", "error");
    tokenInput.focus();
    return;
  }
  setTokenHint("Сохраняю токен…");
  tokenBusy = true;
  tokenSave.disabled = true;
  tokenClear.disabled = true;
  let saved = false;
  try {
    await invoke("set_github_token", { token });
    tokenInput.value = "";
    saved = true;
  } catch (error) {
    setTokenHint(errorText(error), "error");
  } finally {
    tokenBusy = false;
    tokenSave.disabled = false;
    tokenClear.disabled = !(updateState?.has_token ?? false);
  }
  if (!saved) {
    return;
  }
  navigate("main", true);
  try {
    await invoke("check_for_updates");
  } catch (error) {
    setLocalError(errorText(error));
  }
}

async function clearGithubToken(): Promise<void> {
  if (tokenBusy) {
    return;
  }
  tokenBusy = true;
  tokenSave.disabled = true;
  tokenClear.disabled = true;
  try {
    await invoke("clear_github_token");
    tokenInput.value = "";
    setTokenHint("Токен удалён.");
  } catch (error) {
    setTokenHint(errorText(error), "error");
  } finally {
    tokenBusy = false;
    tokenSave.disabled = false;
    tokenClear.disabled = !(updateState?.has_token ?? false);
  }
}

tokenSave.addEventListener("click", () => {
  void saveGithubToken();
});

tokenClear.addEventListener("click", () => {
  void clearGithubToken();
});

tokenInput.addEventListener("keydown", (event) => {
  if (event.key === "Enter") {
    event.preventDefault();
    void saveGithubToken();
  }
});

for (const button of document.querySelectorAll<HTMLButtonElement>("[data-open]")) {
  button.addEventListener("click", () => {
    const view = button.dataset.open as View | undefined;
    if (view && !savingSettings) {
      navigate(view, true);
    }
  });
}

menuContent.addEventListener("click", (event) => {
  const target = event.target;
  if (!(target instanceof Element)) {
    return;
  }
  const option = target.closest<HTMLButtonElement>(".option[data-setting]");
  if (option && !savingSettings) {
    void chooseOption(option);
  }
});

window.addEventListener(
  "keydown",
  (event) => {
    if (activeView === "hotkey") {
      event.preventDefault();
      event.stopPropagation();

      if (event.code === "Escape" || event.key === "Escape") {
        if (!savingSettings) {
          navigate("main", true);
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
      return;
    }

    if (event.code === "Escape" || event.key === "Escape") {
      if (savingSettings) {
        return;
      }
      event.preventDefault();
      event.stopPropagation();
      if (activeView === "main") {
        void invoke("hide_tray_menu").catch((error) => {
          setLocalError(errorText(error));
        });
      } else {
        navigate("main", true);
      }
    }
  },
  true,
);

async function bootstrap(): Promise<void> {
  await Promise.all([
    listen<AppStatus>("dictation:state", (event) => {
      renderStatus(event.payload);
    }),
    listen<Settings>("dictation:settings", (event) => {
      applySettings(event.payload);
    }),
    listen<UpdateState>("update:state", (event) => {
      renderUpdate(event.payload);
    }),
    listen("tray:opened", () => {
      void onTrayOpened();
    }),
  ]);

  navigate("main");
  await refreshAll();
}

void bootstrap();
