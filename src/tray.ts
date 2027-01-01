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
  | "voice"
  | "microphone"
  | "overlay"
  | "corner"
  | "silence"
  | "translation"
  | "sounds"
  | "commands"
  | "command-edit"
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
  voice_activation_enabled: boolean;
  voice_activation_phrases: string;
  sounds_enabled: boolean;
  sound_preset: SoundPreset;
}

type SoundPreset = "first" | "second";
type SoundSlot = "listen" | "stop" | "done";

interface CustomSounds {
  listen: boolean;
  stop: boolean;
  done: boolean;
}

type LaunchMode = "cmd" | "winr";

interface CustomCommand {
  id: string;
  title: string;
  phrase: string;
  action: string;
  mode: LaunchMode;
  toggle: boolean;
  action2: string;
  enabled: boolean;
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
  voice: "Активация по голосу",
  microphone: "Микрофон",
  overlay: "Оверлей",
  corner: "Угол экрана",
  silence: "Тишина до остановки",
  translation: "Перевод",
  sounds: "Звуки",
  commands: "Кастомные команды",
  "command-edit": "Команда",
  autostart: "Автозапуск с Windows",
};

const VIEW_ORDER: View[] = [
  "main",
  "hotkey",
  "voice",
  "microphone",
  "overlay",
  "corner",
  "silence",
  "translation",
  "sounds",
  "commands",
  "command-edit",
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
const summaryVoice = byId<HTMLSpanElement>("summary-voice");
const summaryMicrophone = byId<HTMLSpanElement>("summary-microphone");
const summaryOverlay = byId<HTMLSpanElement>("summary-overlay");
const summaryCorner = byId<HTMLSpanElement>("summary-corner");
const summarySilence = byId<HTMLSpanElement>("summary-silence");
const summaryTranslation = byId<HTMLSpanElement>("summary-translation");
const summarySounds = byId<HTMLSpanElement>("summary-sounds");
const summaryCommands = byId<HTMLSpanElement>("summary-commands");
const summaryAutostart = byId<HTMLSpanElement>("summary-autostart");
const glassSlider = byId<HTMLInputElement>("glass-slider");
const glassValue = byId<HTMLOutputElement>("glass-value");
const updateButton = byId<HTMLButtonElement>("update-button");
const updateLabel = byId<HTMLSpanElement>("update-label");
const updateSummary = byId<HTMLSpanElement>("update-summary");
const updateProgress = byId<HTMLDivElement>("update-progress");
const updateProgressFill = byId<HTMLSpanElement>("update-progress-fill");
const commandsList = byId<HTMLDivElement>("commands-list");
const commandAddButton = byId<HTMLButtonElement>("command-add");
const commandForm = byId<HTMLFormElement>("command-form");
const commandTitleInput = byId<HTMLInputElement>("command-title");
const commandPhraseInput = byId<HTMLTextAreaElement>("command-phrase");
const commandActionInput = byId<HTMLInputElement>("command-action");
const commandAction2Field = byId<HTMLElement>("command-action2-field");
const commandAction2Input = byId<HTMLInputElement>("command-action2");
const commandFormError = byId<HTMLParagraphElement>("command-form-error");
const commandCancelButton = byId<HTMLButtonElement>("command-cancel");
const commandModeButtons = Array.from(
  document.querySelectorAll<HTMLButtonElement>("[data-command-mode]"),
);
const commandToggleButtons = Array.from(
  document.querySelectorAll<HTMLButtonElement>("[data-command-toggle]"),
);
const voicePhrasesInput = byId<HTMLTextAreaElement>("voice-phrases-input");
const voicePhraseError = byId<HTMLParagraphElement>("voice-phrase-error");
const soundPresetButtons = Array.from(
  document.querySelectorAll<HTMLButtonElement>("[data-sound-preset]"),
);
const soundSlots = byId<HTMLDivElement>("sound-slots");
const soundFileInput = byId<HTMLInputElement>("sound-file-input");
const soundError = byId<HTMLParagraphElement>("sound-error");

const viewRoots: Record<View, HTMLElement> = {
  main: byId<HTMLElement>("view-main"),
  hotkey: byId<HTMLElement>("view-hotkey"),
  voice: byId<HTMLElement>("view-voice"),
  microphone: byId<HTMLElement>("view-microphone"),
  overlay: byId<HTMLElement>("view-overlay"),
  corner: byId<HTMLElement>("view-corner"),
  silence: byId<HTMLElement>("view-silence"),
  translation: byId<HTMLElement>("view-translation"),
  sounds: byId<HTMLElement>("view-sounds"),
  commands: byId<HTMLElement>("view-commands"),
  "command-edit": byId<HTMLElement>("view-command-edit"),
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
let customCommands: CustomCommand[] = [];
let editingCommand: number | null = null;
let editingMode: LaunchMode = "cmd";
let editingToggle = false;
let voiceSaveInFlight: Promise<boolean> | null = null;
let customSounds: CustomSounds = { listen: false, stop: false, done: false };
let pendingSoundSlot: SoundSlot | null = null;
let pendingDeleteCommand: number | null = null;
let updateDotsTimer: number | null = null;
let updateDotsIndex = 0;

const UPDATE_DOTS = [".", "..", "...", ""] as const;
const UPDATE_DOTS_INTERVAL_MS = 300;
const PHRASE_FIELD_MAX_HEIGHT = 132;
const MAX_SOUND_BYTES = 2 * 1024 * 1024;
const SOUND_SLOTS: Array<{
  slot: SoundSlot;
  title: string;
}> = [
  { slot: "listen", title: "Начало записи" },
  { slot: "stop", title: "Остановка записи" },
  { slot: "done", title: "Команда выполнена" },
];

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

function stopUpdateDots(): void {
  if (updateDotsTimer !== null) {
    window.clearInterval(updateDotsTimer);
    updateDotsTimer = null;
  }
}

function startUpdateDots(): void {
  stopUpdateDots();
  updateDotsIndex = 0;
  updateSummary.textContent = UPDATE_DOTS[updateDotsIndex];
  updateDotsTimer = window.setInterval(() => {
    updateDotsIndex = (updateDotsIndex + 1) % UPDATE_DOTS.length;
    updateSummary.textContent = UPDATE_DOTS[updateDotsIndex];
  }, UPDATE_DOTS_INTERVAL_MS);
}

function renderUpdate(state: UpdateState | null): void {
  stopUpdateDots();
  updateState = state;
  updateButton.dataset.tone = "";
  updateButton.title = "";
  updateButton.disabled = false;
  updateProgress.hidden = true;
  updateProgressFill.style.width = "0%";

  if (!state) {
    updateLabel.textContent = "Проверить обновление";
    updateSummary.textContent = "";
    return;
  }

  const versionTitle = `Установлена версия ${state.current_version}`;
  updateButton.title = versionTitle;
  switch (state.phase) {
    case "idle":
      updateLabel.textContent = "Проверить обновление";
      updateSummary.textContent = "";
      break;
    case "checking":
      updateLabel.textContent = "Проверить обновление";
      startUpdateDots();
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
      updateSummary.textContent = state.message?.includes("ограничил число проверок")
        ? "лимит GitHub"
        : "ошибка";
      updateButton.dataset.tone = "error";
      if (state.message) {
        updateButton.title = `${versionTitle}\n${state.message}`;
      }
      break;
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
      case "voice_activation_enabled":
        selected = settings.voice_activation_enabled === (value === "true");
        break;
      case "sounds_enabled":
        selected = settings.sounds_enabled === (value === "true");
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
  summaryVoice.textContent = next.voice_activation_enabled
    ? "Включён"
    : "Выключен";
  if (activeView !== "voice" || document.activeElement !== voicePhrasesInput) {
    voicePhrasesInput.value = next.voice_activation_phrases;
    autoGrowPhraseField(voicePhrasesInput);
  }
  const microphone = next.microphone ?? "Системный по умолчанию";
  summaryMicrophone.textContent = microphone;
  summaryMicrophone.title = microphone;
  summaryOverlay.textContent = OVERLAY_LABELS[next.overlay];
  summaryCorner.textContent = CORNER_LABELS[next.corner];
  summarySilence.textContent = `${next.silence_timeout_secs} с`;
  summaryTranslation.textContent = next.translation_enabled
    ? "Включён"
    : "Выключен";
  summarySounds.textContent = next.sounds_enabled
    ? next.sound_preset === "second"
      ? "Тип 2"
      : "Тип 1"
    : "Выключены";
  for (const button of soundPresetButtons) {
    const selected = button.dataset.soundPreset === next.sound_preset;
    button.setAttribute("aria-pressed", String(selected));
  }
  renderSounds();
  glassSlider.value = String(next.glass_transparency);
  glassSlider.setAttribute("aria-valuetext", `${next.glass_transparency}%`);
  glassValue.textContent = `${next.glass_transparency}%`;
  renderHotkeyDisplay(next.hotkey);
  updateSelectedOptions();
}

function renderAutostart(): void {
  summaryAutostart.textContent = autostartEnabled ? "Включён" : "Выключен";
  updateSelectedOptions();
}

function setSoundError(message: string | null): void {
  soundError.textContent = message ?? "";
  soundError.hidden = !message;
}

function soundActionButton(
  label: string,
  action: string,
  slot: SoundSlot,
  tone: "accent" | null = null,
): HTMLButtonElement {
  const button = document.createElement("button");
  button.type = "button";
  button.className = "command-action-button";
  button.dataset.soundAction = action;
  button.dataset.slot = slot;
  if (tone === "accent") {
    button.dataset.tone = "accent";
  }
  button.textContent = label;
  return button;
}

function renderSounds(): void {
  const preset = settings?.sound_preset ?? "first";
  const presetLabel = preset === "second" ? "Тип 2" : "Тип 1";
  for (const button of soundPresetButtons) {
    const selected = button.dataset.soundPreset === preset;
    button.setAttribute("aria-pressed", String(selected));
  }
  soundSlots.replaceChildren();
  for (const definition of SOUND_SLOTS) {
    const isCustom = customSounds[definition.slot];
    const card = document.createElement("div");
    card.className = "sound-card";
    card.dataset.slot = definition.slot;
    card.dataset.custom = String(isCustom);

    const copy = document.createElement("div");
    copy.className = "sound-copy";
    const title = document.createElement("span");
    title.className = "sound-title";
    title.textContent = definition.title;
    const status = document.createElement("span");
    status.className = "sound-status";
    status.textContent = isCustom ? "Свой звук" : `Встроенный · ${presetLabel}`;
    copy.append(title, status);

    const actions = document.createElement("div");
    actions.className = "sound-actions";
    actions.append(
      soundActionButton("Прослушать", "preview", definition.slot, "accent"),
      soundActionButton(isCustom ? "Заменить" : "Выбрать WAV", "choose", definition.slot),
    );
    if (isCustom) {
      actions.append(soundActionButton("Сбросить", "reset", definition.slot));
    }
    card.append(copy, actions);
    soundSlots.append(card);
  }
}

async function previewSound(slot: SoundSlot): Promise<void> {
  if (savingSettings) {
    return;
  }
  setSoundError(null);
  try {
    await invoke("preview_sound", { slot });
  } catch (error) {
    setSoundError(errorText(error));
  }
}

async function saveSoundPreset(button: HTMLButtonElement): Promise<void> {
  if (!settings || savingSettings) {
    return;
  }
  const preset: SoundPreset = button.dataset.soundPreset === "second" ? "second" : "first";
  if (settings.sound_preset === preset) {
    return;
  }
  setLocalError(null);
  const error = await saveSettings({ ...settings, sound_preset: preset });
  if (error) {
    setLocalError(error);
  }
}

async function importSoundFile(file: File): Promise<void> {
  const slot = pendingSoundSlot;
  pendingSoundSlot = null;
  if (!slot) {
    return;
  }
  setSoundError(null);
  soundFileInput.value = "";
  if (file.size > MAX_SOUND_BYTES) {
    setSoundError("Файл звука больше 2 МБ.");
    return;
  }
  try {
    const bytes = Array.from(new Uint8Array(await file.arrayBuffer()));
    customSounds = await invoke<CustomSounds>("set_custom_sound", {
      slot,
      fileName: file.name,
      bytes,
    });
    renderSounds();
  } catch (error) {
    setSoundError(errorText(error));
  }
}

async function resetSound(slot: SoundSlot): Promise<void> {
  setSoundError(null);
  try {
    customSounds = await invoke<CustomSounds>("reset_custom_sound", { slot });
    renderSounds();
  } catch (error) {
    setSoundError(errorText(error));
  }
}

function setCommandFormError(message: string | null): void {
  commandFormError.textContent = message ?? "";
  commandFormError.hidden = !message;
}

function setVoicePhraseError(message: string | null): void {
  voicePhraseError.textContent = message ?? "";
  voicePhraseError.hidden = !message;
}

function setCommandFieldInvalid(
  input: HTMLInputElement | HTMLTextAreaElement,
  invalid: boolean,
): void {
  if (invalid) {
    input.setAttribute("aria-invalid", "true");
  } else {
    input.removeAttribute("aria-invalid");
  }
}

function newCommandId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `cmd-${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

function autoGrowPhraseField(textarea: HTMLTextAreaElement): void {
  if (textarea.offsetParent === null) {
    return;
  }
  textarea.style.height = "auto";
  const border = textarea.offsetHeight - textarea.clientHeight;
  const contentHeight = textarea.scrollHeight + border;
  const height = Math.min(contentHeight, PHRASE_FIELD_MAX_HEIGHT);
  textarea.style.height = `${height}px`;
  textarea.style.overflowY = contentHeight > PHRASE_FIELD_MAX_HEIGHT ? "auto" : "hidden";
}

function updateCommandModeOptions(): void {
  for (const button of commandModeButtons) {
    const selected = button.dataset.commandMode === editingMode;
    button.setAttribute("aria-pressed", String(selected));
  }
  commandActionInput.placeholder =
    editingMode === "winr"
      ? "vpn://connect"
      : 'start "" "C:\\Program Files\\Mozilla Firefox\\firefox.exe"';
  commandAction2Input.placeholder =
    editingMode === "winr" ? "Например, отключить VPN" : "Например, выключить VPN";
}

function updateCommandToggleOptions(): void {
  for (const button of commandToggleButtons) {
    const selected = (button.dataset.commandToggle === "toggle") === editingToggle;
    button.setAttribute("aria-pressed", String(selected));
  }
  commandAction2Field.hidden = !editingToggle;
  commandAction2Input.required = editingToggle;
}

function renderCommandsSummary(): void {
  const total = customCommands.length;
  const enabled = customCommands.filter((command) => command.enabled).length;
  summaryCommands.textContent = total === 0 ? "нет" : `${enabled}/${total}`;
  summaryCommands.title =
    total === 0 ? "Команд пока нет" : `Включено ${enabled} из ${total}`;
}

function commandButton(
  label: string,
  action: string,
  index: number | null,
  tone: "danger" | null = null,
): HTMLButtonElement {
  const button = document.createElement("button");
  button.type = "button";
  button.className = "command-action-button";
  button.dataset.commandAction = action;
  if (index !== null) {
    button.dataset.index = String(index);
  }
  if (tone === "danger") {
    button.dataset.tone = "danger";
  }
  button.textContent = label;
  return button;
}

function renderCommands(): void {
  renderCommandsSummary();
  commandsList.replaceChildren();
  if (customCommands.length === 0) {
    const empty = document.createElement("p");
    empty.className = "menu-note command-empty";
    empty.textContent =
      "Команд пока нет. Добавьте первую, например «Открыть Firefox».";
    commandsList.append(empty);
    return;
  }

  customCommands.forEach((command, index) => {
    const card = document.createElement("div");
    card.className = "command-card";
    card.setAttribute("role", "listitem");
    card.dataset.disabled = String(!command.enabled);

    const head = document.createElement("div");
    head.className = "command-head";

    const copy = document.createElement("div");
    copy.className = "command-copy";
    const titleText = command.title || command.phrase;
    const title = document.createElement("span");
    title.className = "command-title";
    title.textContent = titleText;
    title.title = titleText;
    const phrase = document.createElement("span");
    phrase.className = "command-phrase";
    phrase.textContent = `«${command.phrase}»`;
    phrase.title = command.phrase;
    copy.append(title, phrase);
    if (command.toggle) {
      const kind = document.createElement("span");
      kind.className = "command-kind";
      kind.textContent = "Переключатель";
      copy.append(kind);
    }

    const toggle = document.createElement("button");
    toggle.type = "button";
    toggle.className = "command-toggle";
    toggle.dataset.commandAction = "toggle";
    toggle.dataset.index = String(index);
    toggle.setAttribute("aria-pressed", String(command.enabled));
    toggle.setAttribute(
      "aria-label",
      `${command.enabled ? "Выключить" : "Включить"} команду «${titleText}»`,
    );
    toggle.title = command.enabled ? "Выключить" : "Включить";
    head.append(copy, toggle);

    const actions = document.createElement("div");
    actions.className = "command-actions";
    if (pendingDeleteCommand === index) {
      actions.append(
        commandButton("Отмена", "cancel-delete", null),
        commandButton("Точно удалить", "delete", index, "danger"),
      );
    } else {
      actions.append(
        commandButton("Изменить", "edit", index),
        commandButton("Дублировать", "duplicate", index),
        commandButton("Удалить", "ask-delete", index, "danger"),
      );
    }
    card.append(head, actions);
    commandsList.append(card);
  });
}

function openCommandEditor(index: number | null): void {
  const command = index === null ? null : customCommands[index] ?? null;
  editingCommand = command ? index : null;
  pendingDeleteCommand = null;
  commandTitleInput.value = command?.title ?? "";
  commandPhraseInput.value = command?.phrase ?? "";
  commandActionInput.value = command?.action ?? "";
  commandAction2Input.value = command?.action2 ?? "";
  editingMode = command?.mode ?? "cmd";
  editingToggle = command?.toggle ?? false;
  updateCommandModeOptions();
  updateCommandToggleOptions();
  setCommandFormError(null);
  setCommandFieldInvalid(commandPhraseInput, false);
  setCommandFieldInvalid(commandActionInput, false);
  setCommandFieldInvalid(commandAction2Input, false);
  navigate("command-edit");
  autoGrowPhraseField(commandPhraseInput);
  commandTitleInput.focus({ preventScroll: true });
}

async function saveCommands(next: CustomCommand[]): Promise<string | null> {
  if (savingSettings) {
    return "Дождитесь сохранения предыдущих изменений.";
  }
  setSaving(true);
  try {
    customCommands = await invoke<CustomCommand[]>("set_custom_commands", {
      commands: next,
    });
    renderCommands();
    return null;
  } catch (error) {
    return errorText(error);
  } finally {
    setSaving(false);
  }
}

async function toggleCommand(index: number): Promise<void> {
  const command = customCommands[index];
  if (!command) {
    return;
  }
  pendingDeleteCommand = null;
  setLocalError(null);
  const next = customCommands.map((item, itemIndex) =>
    itemIndex === index ? { ...item, enabled: !item.enabled } : item,
  );
  const error = await saveCommands(next);
  if (error) {
    setLocalError(error);
  }
  renderCommands();
}

async function deleteCommand(index: number): Promise<void> {
  if (!customCommands[index]) {
    return;
  }
  pendingDeleteCommand = null;
  setLocalError(null);
  const next = customCommands.filter((_, itemIndex) => itemIndex !== index);
  const error = await saveCommands(next);
  if (error) {
    setLocalError(error);
    renderCommands();
  } else {
    navigate("commands", true);
  }
}

async function duplicateCommand(index: number): Promise<void> {
  const command = customCommands[index];
  if (!command) {
    return;
  }
  const title = command.title || command.phrase;
  const copy: CustomCommand = {
    ...command,
    id: newCommandId(),
    title: `${title} (копия)`,
  };
  const next = [
    ...customCommands.slice(0, index + 1),
    copy,
    ...customCommands.slice(index + 1),
  ];
  pendingDeleteCommand = null;
  setLocalError(null);
  const error = await saveCommands(next);
  if (error) {
    setLocalError(error);
    return;
  }
  navigate("commands", true);
}

async function flushVoicePhrases(): Promise<boolean> {
  if (voiceSaveInFlight) {
    return voiceSaveInFlight;
  }
  if (!settings) {
    return false;
  }
  setVoicePhraseError(null);
  const value = voicePhrasesInput.value.trim();
  if (value === settings.voice_activation_phrases) {
    return true;
  }
  if (savingSettings) {
    setVoicePhraseError("Дождитесь сохранения предыдущих изменений.");
    return false;
  }
  setLocalError(null);
  const run = (async () => {
    const error = await saveSettings({
      ...settings!,
      voice_activation_phrases: value,
    });
    if (error) {
      setVoicePhraseError(error);
      voicePhrasesInput.value = value;
      autoGrowPhraseField(voicePhrasesInput);
      return false;
    }
    if (document.activeElement !== voicePhrasesInput) {
      voicePhrasesInput.value = settings?.voice_activation_phrases ?? "";
      autoGrowPhraseField(voicePhrasesInput);
    }
    return true;
  })();
  voiceSaveInFlight = run;
  try {
    return await run;
  } finally {
    voiceSaveInFlight = null;
  }
}

async function submitCommandForm(): Promise<void> {
  if (savingSettings) {
    return;
  }
  setCommandFormError(null);
  setCommandFieldInvalid(commandPhraseInput, false);
  setCommandFieldInvalid(commandActionInput, false);
  setCommandFieldInvalid(commandAction2Input, false);
  const phrase = commandPhraseInput.value.trim();
  const action = commandActionInput.value.trim();
  const action2 = commandAction2Input.value.trim();
  if (!phrase || !/[\p{L}\p{N}]/u.test(phrase)) {
    setCommandFormError("Укажите хотя бы одну фразу команды.");
    setCommandFieldInvalid(commandPhraseInput, true);
    commandPhraseInput.focus();
    return;
  }
  if (!action) {
    setCommandFormError("Укажите действие команды.");
    setCommandFieldInvalid(commandActionInput, true);
    commandActionInput.focus();
    return;
  }
  if (editingToggle && !action2) {
    setCommandFormError("Укажите второе действие для переключателя.");
    setCommandFieldInvalid(commandAction2Input, true);
    commandAction2Input.focus();
    return;
  }
  const existing =
    editingCommand === null ? null : customCommands[editingCommand] ?? null;
  const command: CustomCommand = {
    id: existing?.id || newCommandId(),
    title: commandTitleInput.value.trim(),
    phrase,
    action,
    action2: editingToggle ? action2 : "",
    mode: editingMode,
    toggle: editingToggle,
    enabled: existing?.enabled ?? true,
  };
  const next =
    editingCommand === null
      ? [...customCommands, command]
      : customCommands.map((item, index) =>
          index === editingCommand ? command : item,
        );
  setLocalError(null);
  const error = await saveCommands(next);
  if (error) {
    setCommandFormError(error);
    return;
  }
  editingCommand = null;
  navigate("commands", true);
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
  if (activeView === "commands") {
    const first = commandsList.querySelector<HTMLButtonElement>("button");
    (first ?? commandAddButton).focus({ preventScroll: true });
    return;
  }
  if (activeView === "command-edit") {
    commandTitleInput.focus({ preventScroll: true });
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
  headerTitle.textContent = main
    ? "TinyDictate"
    : view === "command-edit"
      ? editingCommand === null
        ? "Новая команда"
        : "Изменить команду"
      : VIEW_TITLES[view];
  headerSubtitle.textContent = main ? "Настройки" : "";

  if (view === "hotkey") {
    setHotkeyHint("Нажмите новое сочетание. Для отмены нажмите Esc.");
    renderHotkeyDisplay(settings?.hotkey ?? "");
  } else {
    setHotkeyHint(null);
  }
  if (view === "voice") {
    voicePhrasesInput.value = settings?.voice_activation_phrases ?? "";
    setVoicePhraseError(null);
    autoGrowPhraseField(voicePhrasesInput);
  }
  if (view === "sounds") {
    setSoundError(null);
    renderSounds();
  }
  if (view === "commands") {
    editingCommand = null;
    pendingDeleteCommand = null;
    renderCommands();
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
    case "translation_enabled":
      return { translation_enabled: value === "true" };
    case "voice_activation_enabled":
      return { voice_activation_enabled: value === "true" };
    case "sounds_enabled":
      return { sounds_enabled: value === "true" };
    default:
      return null;
  }
}

async function chooseOption(option: HTMLButtonElement): Promise<void> {
  if (!settings || savingSettings) {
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
      message: `Клавиша «${shown}» не поддерживается. Доступны латинские буквы в английской раскладке, цифры, клавиши от F1 до F12, Space, Enter и Tab.`,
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
      `${error} Нажмите другое сочетание или Esc, чтобы отменить.`,
      "error",
    );
  }
}

async function chooseOptionAfterVoiceSave(option: HTMLButtonElement): Promise<void> {
  if (voiceSaveInFlight) {
    await voiceSaveInFlight;
  }
  if (savingSettings) {
    return;
  }
  await chooseOption(option);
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
    customCommands = await invoke<CustomCommand[]>("get_custom_commands");
  } catch (error) {
    customCommands = [];
    setLocalError(`Не удалось загрузить кастомные команды: ${errorText(error)}`);
  }
  renderCommands();

  try {
    customSounds = await invoke<CustomSounds>("get_custom_sounds");
  } catch (error) {
    customSounds = { listen: false, stop: false, done: false };
    setLocalError(`Не удалось загрузить звуки: ${errorText(error)}`);
  }
  renderSounds();

  try {
    const state = await invoke<UpdateState>("get_update_state");
    renderUpdate(state);
  } catch (error) {
    setLocalError(errorText(error));
  }
}

async function onTrayOpened(): Promise<void> {
  if (activeView === "voice") {
    await flushVoicePhrases();
  }
  editingCommand = null;
  pendingDeleteCommand = null;
  setCommandFormError(null);
  navigate("main");
  await refreshAll();
}

async function goBack(): Promise<void> {
  if (activeView === "voice") {
    if (savingSettings && !voiceSaveInFlight) {
      return;
    }
    if (!(await flushVoicePhrases())) {
      return;
    }
  }
  if (savingSettings) {
    return;
  }
  if (activeView === "command-edit") {
    editingCommand = null;
    navigate("commands", true);
  } else {
    navigate("main", true);
  }
}

backButton.addEventListener("click", () => {
  void goBack();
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
  if (option) {
    void chooseOptionAfterVoiceSave(option);
  }
});

commandsList.addEventListener("click", (event) => {
  const target = event.target;
  if (!(target instanceof Element) || savingSettings) {
    return;
  }
  const button = target.closest<HTMLButtonElement>("[data-command-action]");
  if (!button) {
    return;
  }
  const index = Number(button.dataset.index);
  switch (button.dataset.commandAction) {
    case "toggle":
      void toggleCommand(index);
      break;
      case "edit":
        openCommandEditor(index);
        break;
      case "duplicate":
        void duplicateCommand(index);
        break;
    case "ask-delete":
      pendingDeleteCommand = index;
      renderCommands();
      break;
    case "cancel-delete":
      pendingDeleteCommand = null;
      renderCommands();
      break;
    case "delete":
      void deleteCommand(index);
      break;
    default:
      break;
  }
});

commandAddButton.addEventListener("click", () => {
  if (!savingSettings) {
    openCommandEditor(null);
  }
});

commandForm.addEventListener("submit", (event) => {
  event.preventDefault();
  void submitCommandForm();
});

commandCancelButton.addEventListener("click", () => {
  if (!savingSettings) {
    editingCommand = null;
    navigate("commands", true);
  }
});

for (const button of commandModeButtons) {
  button.addEventListener("click", () => {
    if (savingSettings) {
      return;
    }
    editingMode = button.dataset.commandMode === "winr" ? "winr" : "cmd";
    updateCommandModeOptions();
  });
}

for (const button of commandToggleButtons) {
  button.addEventListener("click", () => {
    if (savingSettings) {
      return;
    }
    editingToggle = button.dataset.commandToggle === "toggle";
    updateCommandToggleOptions();
    setCommandFieldInvalid(commandAction2Input, false);
    setCommandFormError(null);
  });
}

for (const input of [
  commandTitleInput,
  commandPhraseInput,
  commandActionInput,
  commandAction2Input,
]) {
  input.addEventListener("input", () => {
    setCommandFieldInvalid(input, false);
    setCommandFormError(null);
  });
}

commandPhraseInput.addEventListener("input", () => {
  autoGrowPhraseField(commandPhraseInput);
});

voicePhrasesInput.addEventListener("input", () => {
  setVoicePhraseError(null);
  autoGrowPhraseField(voicePhrasesInput);
});

voicePhrasesInput.addEventListener("blur", () => {
  void flushVoicePhrases();
});

window.addEventListener("blur", () => {
  if (activeView === "voice") {
    void flushVoicePhrases();
  }
});

for (const button of soundPresetButtons) {
  button.addEventListener("click", () => {
    void saveSoundPreset(button);
  });
}

soundSlots.addEventListener("click", (event) => {
  const target = event.target;
  if (!(target instanceof Element)) {
    return;
  }
  const button = target.closest<HTMLButtonElement>("[data-sound-action]");
  if (!button) {
    return;
  }
  const slot = button.dataset.slot;
  if (slot !== "listen" && slot !== "stop" && slot !== "done") {
    return;
  }
  switch (button.dataset.soundAction) {
    case "preview":
      void previewSound(slot);
      break;
    case "choose":
      setSoundError(null);
      pendingSoundSlot = slot;
      soundFileInput.value = "";
      soundFileInput.click();
      break;
    case "reset":
      void resetSound(slot);
      break;
    default:
      break;
  }
});

soundFileInput.addEventListener("change", () => {
  const file = soundFileInput.files?.[0];
  if (!file) {
    pendingSoundSlot = null;
    return;
  }
  void importSoundFile(file);
});

window.addEventListener(
  "contextmenu",
  (event) => {
    event.preventDefault();
  },
  true,
);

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
      } else if (activeView === "voice") {
        void (async () => {
          if (await flushVoicePhrases()) {
            if (!savingSettings) {
              navigate("main", true);
            }
          }
        })();
      } else if (activeView === "command-edit") {
        editingCommand = null;
        navigate("commands", true);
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
