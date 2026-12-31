import "@fontsource/roboto/cyrillic-400.css";
import "@fontsource/roboto/cyrillic-ext-400.css";
import "@fontsource/roboto/latin-400.css";
import "@fontsource/roboto/cyrillic-500.css";
import "@fontsource/roboto/cyrillic-ext-500.css";
import "@fontsource/roboto/latin-500.css";
import "./styles/tokens.css";
import "./styles/overlay.css";

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type OverlayMode = "indicator" | "captions" | "both";
type Phase = "loading" | "idle" | "recording" | "finishing" | "error";

interface Settings {
  hotkey: string;
  microphone: string | null;
  overlay: OverlayMode;
  corner: string;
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

interface TextUpdate {
  committed: string;
  partial: string;
}

function byId<T extends HTMLElement>(id: string): T {
  const element = document.getElementById(id);
  if (!element) {
    throw new Error(`Не найден элемент #${id}`);
  }
  return element as T;
}

const root = byId<HTMLElement>("overlay-root");
const committedEl = byId<HTMLSpanElement>("committed");
const partialEl = byId<HTMLSpanElement>("partial");
const transcriptTextEl = byId<HTMLParagraphElement>("transcript-text");
const transcriptEmptyEl = byId<HTMLParagraphElement>("transcript-empty");

let currentPhase: Phase = "idle";
let text: TextUpdate = { committed: "", partial: "" };

function renderText(): void {
  committedEl.textContent = text.committed;
  partialEl.textContent = text.partial;
  const hasText = text.committed.length > 0 || text.partial.length > 0;
  transcriptTextEl.hidden = !hasText;
  transcriptEmptyEl.hidden = hasText;
  if (hasText) {
    transcriptTextEl.scrollTop = transcriptTextEl.scrollHeight;
  }
}

function applyStatus(status: AppStatus): void {
  root.dataset.phase = status.phase;
  if (status.phase === "recording" && currentPhase !== "recording") {
    text = { committed: "", partial: "" };
    renderText();
  }
  currentPhase = status.phase;
}

function applySettings(settings: Settings): void {
  root.dataset.mode = settings.overlay;
  const transparency = Math.min(80, Math.max(0, settings.glass_transparency)) / 100;
  root.style.setProperty(
    "--glass-alpha-top",
    (0.8 * (1 - transparency)).toFixed(3),
  );
  root.style.setProperty(
    "--glass-alpha-bottom",
    Math.min(1, 1.05 * (1 - transparency)).toFixed(3),
  );
}

async function bootstrap(): Promise<void> {
  await listen<AppStatus>("dictation:state", (event) => {
    applyStatus(event.payload);
  });
  await listen<TextUpdate>("dictation:text", (event) => {
    text = event.payload;
    renderText();
  });
  await listen<Settings>("dictation:settings", (event) => {
    applySettings(event.payload);
  });

  const [settings, status] = await Promise.all([
    invoke<Settings>("get_settings"),
    invoke<AppStatus>("get_status"),
  ]);
  applySettings(settings);
  applyStatus(status);
  renderText();
}

void bootstrap();
