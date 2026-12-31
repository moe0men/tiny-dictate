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
  | "translation"
  | "autostart";
type SubView = Exclude<View, "main">;

type UpdatePhase =
  | "idle"
  | "checking"
  | "available"
  | "downloading"
  | "installing"
  | "uptodate"
  | "error";

interface UpdateState {
  phase: UpdatePhase;
  current_version: string;
  latest_version: string | null;
  progress: number | null;
  message: string | null;
}

interface Settings {
  hotkey: string;
  microphone: string | null;
  overlay: OverlayMode;
  corner: Corner;
  silence_timeout_secs: number;
  glass_transparency: number;
  translation_enabled: boolean;
  translate_to_english_phrase: string;
  translate_to_russian_phrase: string;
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
  translation: "Перевод",
  autostart: "Автозапуск с Windows",
};

const VIEW_ORDER: View[] = [
  "main",
  "hotkey",
  "microphone",
  "overlay",
  "corner",
  "silence",
  "translation",
  "autostart",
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
const menuHeader = document.querySelector<HTMLElement>(".menu-header")!;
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
const summaryTranslation = byId<HTMLSpanElement>("summary-translation");
const summaryAutostart = byId<HTMLSpanElement>("summary-autostart");
const glassSlider = byId<HTMLInputElement>("glass-slider");
const glassValue = byId<HTMLOutputElement>("glass-value");
const updateButton = byId<HTMLButtonElement>("update-button");
const updateLabel = byId<HTMLSpanElement>("update-label");
const updateSummary = byId<HTMLSpanElement>("update-summary");
const updateProgress = byId<HTMLDivElement>("update-progress");
const updateProgressFill = byId<HTMLSpanElement>("update-progress-fill");
const updateNote = byId<HTMLParagraphElement>("update-note");
const translationForm = byId<HTMLFormElement>("translation-form");
const translationToEnglish = byId<HTMLInputElement>("translation-to-english");
const translationToRussian = byId<HTMLInputElement>("translation-to-russian");
const translationHint = byId<HTMLParagraphElement>("translation-hint");

const viewRoots: Record<View, HTMLElement> = {
  main: byId<HTMLElement>("view-main"),
  hotkey: byId<HTMLElement>("view-hotkey"),
  microphone: byId<HTMLElement>("view-microphone"),
  overlay: byId<HTMLElement>("view-overlay"),
  corner: byId<HTMLElement>("view-corner"),
  silence: byId<HTMLElement>("view-silence"),
  translation: byId<HTMLElement>("view-translation"),
  autostart: byId<HTMLElement>("view-autostart"),
};

let settings: Settings | null = null;
let lastStatus: AppStatus | null = null;
let localError: string | null = null;
let availableMicrophones: string[] = [];
let activeView: View = "main";
let savingSettings = false;
let updateState: UpdateState | null = null;
let autostartEnabled = false;
let translationDraftDirty = false;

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
    case "error":
      updateLabel.textContent = "Проверить обновление";
      updateSummary.textContent = "ошибка";
      updateButton.dataset.tone = "error";
      break;
  }
  if (state.phase === "error" && state.message) {
    updateNote.textContent = state.message;
    updateNote.hidden = false;
  }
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

function setTranslationHint(
  message: string | null,
  tone: "error" | null = null,
): void {
  translationHint.textContent = message ?? "";
  if (tone === "error") {
    translationHint.dataset.tone = "error";
  } else {
    delete translationHint.dataset.tone;
  }
}

function normalizePhrase(value: string): string {
  return value.trim().split(/\s+/).filter(Boolean).join(" ");
}

function syncTranslationInputs(force = false): void {
  if (!settings || (!force && translationDraftDirty)) {
    return;
  }
  translationToEnglish.value = settings.translate_to_english_phrase;
  translationToRussian.value = settings.translate_to_russian_phrase;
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
      case "translation_enabled":
        selected = settings.translation_enabled === (value === "true");
        break;
      case "autostart":
        selected = autostartEnabled === (value === "true");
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
  summaryTranslation.textContent = next.translation_enabled
    ? "Включён"
    : "Выключен";
  glassSlider.value = String(next.glass_transparency);
  glassSlider.setAttribute("aria-valuetext", `${next.glass_transparency}%`);
  glassValue.textContent = `${next.glass_transparency}%`;
  renderHotkeyDisplay(next.hotkey);
  syncTranslationInputs();
  updateSelectedOptions();
}

function renderAutostart(): void {
  summaryAutostart.textContent = autostartEnabled ? "Включён" : "Выключен";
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
  if (activeView === "translation") {
    translationToEnglish.focus({ preventScroll: true });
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
  menuHeader.hidden = main;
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
  if (view === "translation") {
    translationDraftDirty = false;
    syncTranslationInputs(true);
    setTranslationHint(null);
  } else {
    setTranslationHint(null);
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
  if (option.dataset.setting === "translation_enabled") {
    const enabled = option.dataset.value === "true";
    setLocalError(null);
    const error = await saveSettings({
      ...settings,
      translation_enabled: enabled,
    });
    if (error) {
      setTranslationHint(error, "error");
    } else {
      setTranslationHint(null);
    }
    return;
  }
  if (option.dataset.setting === "autostart") {
    const enabled = option.dataset.value === "true";
    if (enabled === autostartEnabled) {
      navigate("main");
      return;
    }
    setLocalError(null);
    setSaving(true);
    try {
      await invoke("set_autostart", { enabled });
      autostartEnabled = enabled;
    } catch (error) {
      setLocalError(errorText(error));
    } finally {
      setSaving(false);
    }
    renderAutostart();
    if (autostartEnabled === enabled) {
      navigate("main");
    }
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

async function submitTranslationPhrases(
  event: SubmitEvent,
): Promise<void> {
  event.preventDefault();
  if (!settings || savingSettings) {
    return;
  }
  const toEnglish = normalizePhrase(translationToEnglish.value);
  const toRussian = normalizePhrase(translationToRussian.value);
  translationToEnglish.value = toEnglish;
  translationToRussian.value = toRussian;
  if (!toEnglish || !toRussian) {
    setTranslationHint("Фраза не может быть пустой.", "error");
    return;
  }

  const next = {
    ...settings,
    translate_to_english_phrase: toEnglish,
    translate_to_russian_phrase: toRussian,
  };
  setLocalError(null);
  setTranslationHint(null);
  if (JSON.stringify(next) === JSON.stringify(settings)) {
    translationDraftDirty = false;
    setTranslationHint("Сохранено");
    return;
  }

  const error = await saveSettings(next);
  if (error) {
    setTranslationHint(error, "error");
    return;
  }
  translationDraftDirty = false;
  syncTranslationInputs(true);
  setTranslationHint("Сохранено");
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
    autostartEnabled = await invoke<boolean>("get_autostart");
  } catch (error) {
    setLocalError(`Не удалось прочитать настройку автозапуска: ${errorText(error)}`);
  }
  renderAutostart();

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

translationToEnglish.addEventListener("input", () => {
  translationDraftDirty = true;
  setTranslationHint(null);
});

translationToRussian.addEventListener("input", () => {
  translationDraftDirty = true;
  setTranslationHint(null);
});

translationForm.addEventListener("submit", (event) => {
  event.preventDefault();
  void submitTranslationPhrases(event);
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
