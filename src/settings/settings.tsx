import { ACCOUNT_IDS, type AccountId } from "../accounts/accounts";
import { loadWallpaperImage, prepareWallpaperImage, saveWallpaperImage } from "./wallpaperImage";
import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react";

export type ThemeId =
  | "whatsapp-system"
  | "whatsapp-light"
  | "whatsapp-dark"
  | "omegazap-dark"
  | "omegazap-light"
  | "graphite"
  | "midnight"
  | "oled"
  | "paper"
  | "frost";

export type ResolvedTheme = Exclude<ThemeId, "whatsapp-system">;

export interface ThemeOption {
  id: ThemeId;
  label: string;
  description: string;
  swatch: [string, string, string];
  /** Dark themes; "whatsapp-system" follows the desktop. */
  dark?: boolean;
}

export const THEMES: ThemeOption[] = [
  {
    id: "whatsapp-system",
    label: "WhatsApp (system)",
    description: "Light or dark, following your desktop",
    swatch: ["#ffffff", "#111b21", "#00a884"],
  },
  {
    id: "whatsapp-light",
    label: "WhatsApp light",
    description: "The WhatsApp Web look",
    swatch: ["#efeae2", "#d9fdd3", "#00a884"],
  },
  {
    id: "whatsapp-dark",
    label: "WhatsApp dark",
    description: "WhatsApp Web in dark mode",
    swatch: ["#0b141a", "#005c4b", "#00a884"],
    dark: true,
  },
  {
    id: "omegazap-light",
    label: "Omega Zap mint",
    description: "Soft mint with teal accents",
    swatch: ["#eef5f1", "#c8ebe0", "#0f9f7a"],
  },
  {
    id: "omegazap-dark",
    label: "Omega Zap ink",
    description: "Near-black with teal accents",
    swatch: ["#0b1210", "#1a3d36", "#2dd4a8"],
    dark: true,
  },
  {
    id: "paper",
    label: "Paper",
    description: "Warm cream with terracotta",
    swatch: ["#f3ecdf", "#fbe2c8", "#c0571a"],
  },
  {
    id: "frost",
    label: "Frost",
    description: "Cool light blue",
    swatch: ["#e9eff7", "#d6e5ff", "#2f6fe4"],
  },
  {
    id: "graphite",
    label: "Graphite",
    description: "Neutral dark grey, like macOS",
    swatch: ["#121214", "#1d4d33", "#30d158"],
    dark: true,
  },
  {
    id: "midnight",
    label: "Midnight",
    description: "Deep indigo with violet",
    swatch: ["#0c0f1f", "#3b318a", "#9585ff"],
    dark: true,
  },
  {
    id: "oled",
    label: "OLED black",
    description: "Pure black, nothing lit that needn't be",
    swatch: ["#000000", "#0c3b31", "#00c896"],
    dark: true,
  },
];

export type Accent = "theme" | "green" | "teal" | "blue" | "violet" | "pink" | "orange" | "graphite";

/** Colours laid over the theme's own; `color` is the swatch. Their shades are in appearance.css. */
export const ACCENTS: { id: Accent; label: string; color: string }[] = [
  { id: "theme", label: "Theme's own", color: "var(--accent)" },
  { id: "green", label: "Green", color: "#00a884" },
  { id: "teal", label: "Teal", color: "#0f9f7a" },
  { id: "blue", label: "Blue", color: "#2f6fe4" },
  { id: "violet", label: "Violet", color: "#7655ea" },
  { id: "pink", label: "Pink", color: "#d6336c" },
  { id: "orange", label: "Orange", color: "#d9620f" },
  { id: "graphite", label: "Graphite", color: "#52525b" },
];

export type BubbleShape = "classic" | "rounded" | "sharp";

export const BUBBLE_SHAPES: { id: BubbleShape; label: string }[] = [
  { id: "classic", label: "Classic" },
  { id: "rounded", label: "Rounded" },
  { id: "sharp", label: "Sharp" },
];

export type Wallpaper = "theme" | "glow" | "dots" | "plain" | "image";

export const WALLPAPERS: { id: Wallpaper; label: string }[] = [
  { id: "theme", label: "Theme's own" },
  { id: "glow", label: "Glow" },
  { id: "dots", label: "Dots" },
  { id: "plain", label: "Plain" },
  { id: "image", label: "Your picture" },
];

/** How much a picture behind the chats is darkened, in %. */
export const WALLPAPER_DIM = { min: 0, max: 80, step: 5 };

export type TextSize = "small" | "medium" | "large" | "xlarge";

export const TEXT_SIZES: { id: TextSize; label: string; px: number }[] = [
  { id: "small", label: "Small", px: 13 },
  { id: "medium", label: "Medium", px: 14.2 },
  { id: "large", label: "Large", px: 16 },
  { id: "xlarge", label: "Extra large", px: 18 },
];

export type TrayBadge = "graphite" | "green" | "red" | "blue";

export interface TrayBadgeOption {
  id: TrayBadge;
  label: string;
  /** Top and bottom of its gradient, as the tray draws it. */
  gradient: [string, string];
}

export const TRAY_BADGES: TrayBadgeOption[] = [
  { id: "graphite", label: "Graphite", gradient: ["#4a505a", "#23272e"] },
  { id: "green", label: "Green", gradient: ["#25d366", "#00a884"] },
  { id: "red", label: "Red", gradient: ["#ff4d5e", "#e0243b"] },
  { id: "blue", label: "Blue", gradient: ["#4c9aff", "#1d6ff2"] },
];

export const ZOOM_STEPS = [0.5, 0.67, 0.75, 0.8, 0.9, 1, 1.1, 1.25, 1.5, 1.75, 2];
/** Wide enough for every filter chip, with unread counts, and the "+" after them. */
export const SIDEBAR_DEFAULT = 520;
/** The default before 0.0.4: a list still at it never chose a width, so it moves to the new one. */
const SIDEBAR_OLD_DEFAULT = 400;
export const SIDEBAR_MIN = 300;
export const SIDEBAR_MAX = 640;
/** The conversation pane never gets narrower than this while resizing. */
export const CHAT_MIN = 380;

export const LONG_TEXT_CHARS = { min: 200, max: 5000, step: 100 };
export const LONG_TEXT_LINES = { min: 4, max: 100, step: 2 };

/** How message info lists who got and read a message of ours. */
export type MessageInfoLayout = "progress" | "whatsapp" | "signal";
export const MESSAGE_INFO_LAYOUTS: { value: MessageInfoLayout; label: string }[] = [
  { value: "progress", label: "Progress, then everyone" },
  { value: "whatsapp", label: "Read by and delivered to, as on WhatsApp" },
  { value: "signal", label: "Grouped with counts, as on Signal" },
];

export interface Settings {
  theme: ThemeId;
  /** Accent colour over the theme's own. */
  accent: Accent;
  bubbles: BubbleShape;
  wallpaper: Wallpaper;
  /** How much the "image" wallpaper is darkened, in %. */
  wallpaperDim: number;
  /** Size of the text in messages. */
  textSize: TextSize;
  zoom: number;
  /** The account whose chats are shown while accounts are kept apart. */
  activeAccount: AccountId;
  /** One chat list for every linked account, instead of one per account. */
  unifiedInbox: boolean;
  /** Fetch the full-size picture of a link card instead of keeping the small one. */
  largeLinkPreviews: boolean;
  /** Play TikTok, Instagram, YouTube Shorts and X video links inside the chat. */
  inlineVideos: boolean;
  /** The chat list shows a reaction newer than the last message in its place, as WhatsApp does. */
  reactionsInList: boolean;
  /** Make a card for a link that came without one, from the page itself. */
  fetchLinkPreviews: boolean;
  /** GIFs at the size they were sent and smaller stickers, instead of WhatsApp's sizes. */
  compactMedia: boolean;
  messageInfoLayout: MessageInfoLayout;
  /** Long texts show their start and a "Read more". */
  shortenLongTexts: boolean;
  /** Where a long text is cut: at most this many characters... */
  longTextChars: number;
  /** ...and this many lines. */
  longTextLines: number;
  /** Desktop notifications for new messages and reactions. */
  notifications: boolean;
  /** Show what a message says in its notification. */
  notificationPreview: boolean;
  /** Colour of the unread count on the tray icon. */
  trayBadge: TrayBadge;
  /** Clicking a notification opens its chat, rather than pointing it out in the list. */
  notificationOpensChat: boolean;
  /** Let the other side see "typing…" while we write. */
  sendTyping: boolean;
  /** The microphone voice messages are recorded with; `null` follows the system's. */
  microphone: string | null;
}

const DEFAULTS: Settings = {
  theme: "whatsapp-system",
  accent: "theme",
  bubbles: "classic",
  wallpaper: "theme",
  wallpaperDim: 20,
  textSize: "medium",
  zoom: 1,
  activeAccount: "whatsapp",
  unifiedInbox: false,
  largeLinkPreviews: true,
  inlineVideos: true,
  reactionsInList: true,
  fetchLinkPreviews: true,
  compactMedia: false,
  messageInfoLayout: "progress",
  shortenLongTexts: true,
  longTextChars: 700,
  longTextLines: 18,
  notifications: true,
  notificationPreview: true,
  trayBadge: "red",
  notificationOpensChat: false,
  sendTyping: true,
  microphone: null,
};

/** The choices the Appearance page sets, and what they start as. */
export type Appearance = Pick<Settings, "theme" | "accent" | "bubbles" | "wallpaper" | "textSize">;

export const DEFAULT_APPEARANCE: Appearance = {
  theme: DEFAULTS.theme,
  accent: DEFAULTS.accent,
  bubbles: DEFAULTS.bubbles,
  wallpaper: DEFAULTS.wallpaper,
  textSize: DEFAULTS.textSize,
};

const STORAGE_KEY = "omega-zap-settings";

function clamp(value: number, min: number, max: number) {
  return Math.min(max, Math.max(min, value));
}

/** `value` when it is one of `options`, else `fallback`. */
function pick<T extends string>(options: { id: T }[], value: unknown, fallback: T): T {
  return options.some((o) => o.id === value) ? (value as T) : fallback;
}

/** What was saved: the settings, and the chat list's width beside them. */
type Stored = Partial<Settings> & { sidebarWidth?: unknown };

function readStored(): Stored {
  try {
    return (JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "null") as Stored | null) ?? {};
  } catch {
    return {};
  }
}

function loadSidebarWidth(parsed: Stored): number {
  const saved = Number(parsed.sidebarWidth);
  if (!saved || saved === SIDEBAR_OLD_DEFAULT) return SIDEBAR_DEFAULT;
  return clamp(saved, SIDEBAR_MIN, SIDEBAR_MAX);
}

function load(parsed: Stored): Settings {
  return {
    theme: THEMES.some((t) => t.id === parsed.theme) ? (parsed.theme as ThemeId) : DEFAULTS.theme,
    accent: pick(ACCENTS, parsed.accent, DEFAULTS.accent),
    bubbles: pick(BUBBLE_SHAPES, parsed.bubbles, DEFAULTS.bubbles),
    wallpaper: pick(WALLPAPERS, parsed.wallpaper, DEFAULTS.wallpaper),
    wallpaperDim: Number.isFinite(parsed.wallpaperDim)
      ? clamp(parsed.wallpaperDim as number, WALLPAPER_DIM.min, WALLPAPER_DIM.max)
      : DEFAULTS.wallpaperDim,
    textSize: pick(TEXT_SIZES, parsed.textSize, DEFAULTS.textSize),
    zoom: ZOOM_STEPS.includes(parsed.zoom ?? NaN) ? (parsed.zoom as number) : DEFAULTS.zoom,
    activeAccount: ACCOUNT_IDS.includes(parsed.activeAccount as AccountId)
      ? (parsed.activeAccount as AccountId)
      : DEFAULTS.activeAccount,
    unifiedInbox: parsed.unifiedInbox === true,
    largeLinkPreviews: parsed.largeLinkPreviews !== false,
    inlineVideos: parsed.inlineVideos !== false,
    reactionsInList: parsed.reactionsInList !== false,
    fetchLinkPreviews: parsed.fetchLinkPreviews !== false,
    compactMedia: parsed.compactMedia === true,
    messageInfoLayout: MESSAGE_INFO_LAYOUTS.some((l) => l.value === parsed.messageInfoLayout)
      ? (parsed.messageInfoLayout as MessageInfoLayout)
      : DEFAULTS.messageInfoLayout,
    shortenLongTexts: parsed.shortenLongTexts !== false,
    longTextChars: Number.isFinite(parsed.longTextChars)
      ? clamp(parsed.longTextChars as number, LONG_TEXT_CHARS.min, LONG_TEXT_CHARS.max)
      : DEFAULTS.longTextChars,
    longTextLines: Number.isFinite(parsed.longTextLines)
      ? clamp(parsed.longTextLines as number, LONG_TEXT_LINES.min, LONG_TEXT_LINES.max)
      : DEFAULTS.longTextLines,
    notifications: parsed.notifications !== false,
    notificationPreview: parsed.notificationPreview !== false,
    notificationOpensChat: parsed.notificationOpensChat === true,
    sendTyping: parsed.sendTyping !== false,
    microphone: typeof parsed.microphone === "string" && parsed.microphone ? parsed.microphone : null,
    trayBadge: TRAY_BADGES.some((b) => b.id === parsed.trayBadge) ? (parsed.trayBadge as TrayBadge) : DEFAULTS.trayBadge,
  };
}

interface SettingsContextValue {
  settings: Settings;
  resolvedTheme: ResolvedTheme;
  setTheme: (theme: ThemeId) => void;
  setAccent: (accent: Accent) => void;
  setBubbles: (bubbles: BubbleShape) => void;
  setWallpaper: (wallpaper: Wallpaper) => void;
  setTextSize: (size: TextSize) => void;
  setWallpaperDim: (dim: number) => void;
  /** The picture chosen for behind the chats, as a URL, once loaded. */
  wallpaperImage: string | null;
  /** Keeps a new picture (scaled down) and shows it, or forgets it; throws when the file isn't a picture. */
  setWallpaperImage: (file: File | null) => Promise<void>;
  /** Sets several appearance choices at once, as "Restore defaults" and its undo do. */
  setAppearance: (appearance: Appearance) => void;
  setZoom: (zoom: number) => void;
  zoomIn: () => void;
  zoomOut: () => void;
  resetZoom: () => void;
  setActiveAccount: (account: AccountId) => void;
  setUnifiedInbox: (unified: boolean) => void;
  setLargeLinkPreviews: (large: boolean) => void;
  setInlineVideos: (inline: boolean) => void;
  setReactionsInList: (on: boolean) => void;
  setCompactMedia: (compact: boolean) => void;
  setMessageInfoLayout: (layout: MessageInfoLayout) => void;
  setFetchLinkPreviews: (on: boolean) => void;
  setShortenLongTexts: (on: boolean) => void;
  setLongTextChars: (chars: number) => void;
  setLongTextLines: (lines: number) => void;
  setNotifications: (on: boolean) => void;
  setNotificationPreview: (on: boolean) => void;
  setTrayBadge: (badge: TrayBadge) => void;
  setSendTyping: (on: boolean) => void;
  setMicrophone: (id: string | null) => void;
  setNotificationOpensChat: (on: boolean) => void;
}

const SettingsContext = createContext<SettingsContextValue | null>(null);

function useSystemDark() {
  const query = "(prefers-color-scheme: dark)";
  const [dark, setDark] = useState(() => window.matchMedia(query).matches);
  useEffect(() => {
    const media = window.matchMedia(query);
    const onChange = () => setDark(media.matches);
    media.addEventListener("change", onChange);
    return () => media.removeEventListener("change", onChange);
  }, []);
  return dark;
}

export function SettingsProvider({ children }: { children: ReactNode }) {
  const [stored] = useState(readStored);
  const [settings, setSettings] = useState<Settings>(() => load(stored));
  // The chat list's width has its own state and context: it changes at the
  // end of every drag of the list's edge, and re-rendering everything that
  // reads the settings for it took 100-200ms on WebKitGTK with many chats.
  const [sidebarWidth, setSidebarWidth] = useState(() => loadSidebarWidth(stored));
  const systemDark = useSystemDark();

  const resolvedTheme: ResolvedTheme =
    settings.theme === "whatsapp-system"
      ? systemDark
        ? "whatsapp-dark"
        : "whatsapp-light"
      : settings.theme;

  // Appearance is all CSS keyed on these attributes, so changing it restyles
  // without re-rendering anything.
  const { accent, bubbles, wallpaper, wallpaperDim, textSize } = settings;
  useEffect(() => {
    const root = document.documentElement.dataset;
    root.theme = resolvedTheme;
    root.scheme = THEMES.find((t) => t.id === resolvedTheme)?.dark ? "dark" : "light";
    root.accent = accent;
    root.bubbles = bubbles;
    root.wallpaper = wallpaper;
    root.textSize = textSize;
    document.documentElement.style.setProperty("--wallpaper-dim", String(wallpaperDim / 100));
  }, [resolvedTheme, accent, bubbles, wallpaper, wallpaperDim, textSize]);

  const [wallpaperImage, setImageUrl] = useState<string | null>(null);
  const showImage = useCallback((image: Blob | null) => {
    setImageUrl((before) => {
      if (before) URL.revokeObjectURL(before);
      return image ? URL.createObjectURL(image) : null;
    });
  }, []);
  useEffect(() => {
    let alive = true;
    void loadWallpaperImage().then((image) => alive && showImage(image));
    return () => {
      alive = false;
    };
  }, [showImage]);
  useEffect(() => {
    const style = document.documentElement.style;
    if (wallpaperImage) style.setProperty("--wallpaper-image", `url("${wallpaperImage}")`);
    else style.removeProperty("--wallpaper-image");
  }, [wallpaperImage]);
  const setWallpaperImage = useCallback(
    async (file: File | null) => {
      const image = file ? await prepareWallpaperImage(file) : null;
      await saveWallpaperImage(image);
      showImage(image);
    },
    [showImage],
  );

  useEffect(() => {
    const id = window.setTimeout(() => {
      localStorage.setItem(STORAGE_KEY, JSON.stringify({ ...settings, sidebarWidth }));
    }, 150);
    return () => window.clearTimeout(id);
  }, [settings, sidebarWidth]);

  const setZoom = useCallback((zoom: number) => {
    setSettings((s) => ({ ...s, zoom: clamp(zoom, ZOOM_STEPS[0], ZOOM_STEPS[ZOOM_STEPS.length - 1]) }));
  }, []);

  const stepZoom = useCallback((direction: 1 | -1) => {
    setSettings((s) => {
      const index = ZOOM_STEPS.findIndex((z) => z >= s.zoom - 0.001);
      const current = index === -1 ? ZOOM_STEPS.indexOf(1) : index;
      const next = clamp(current + direction, 0, ZOOM_STEPS.length - 1);
      return { ...s, zoom: ZOOM_STEPS[next] };
    });
  }, []);

  const value = useMemo<SettingsContextValue>(
    () => ({
      settings,
      resolvedTheme,
      setTheme: (theme) => setSettings((s) => ({ ...s, theme })),
      setAccent: (accent) => setSettings((s) => ({ ...s, accent })),
      setBubbles: (bubbles) => setSettings((s) => ({ ...s, bubbles })),
      setWallpaper: (wallpaper) => setSettings((s) => ({ ...s, wallpaper })),
      setTextSize: (textSize) => setSettings((s) => ({ ...s, textSize })),
      setWallpaperDim: (dim) =>
        setSettings((s) => ({ ...s, wallpaperDim: clamp(dim, WALLPAPER_DIM.min, WALLPAPER_DIM.max) })),
      wallpaperImage,
      setWallpaperImage,
      setAppearance: (appearance) => setSettings((s) => ({ ...s, ...appearance })),
      setZoom,
      zoomIn: () => stepZoom(1),
      zoomOut: () => stepZoom(-1),
      resetZoom: () => setZoom(1),
      setActiveAccount: (activeAccount) => setSettings((s) => ({ ...s, activeAccount })),
      setUnifiedInbox: (unifiedInbox) => setSettings((s) => ({ ...s, unifiedInbox })),
      setLargeLinkPreviews: (largeLinkPreviews) => setSettings((s) => ({ ...s, largeLinkPreviews })),
      setInlineVideos: (inlineVideos) => setSettings((s) => ({ ...s, inlineVideos })),
      setReactionsInList: (reactionsInList) => setSettings((s) => ({ ...s, reactionsInList })),
      setFetchLinkPreviews: (fetchLinkPreviews) => setSettings((s) => ({ ...s, fetchLinkPreviews })),
      setCompactMedia: (compactMedia) => setSettings((s) => ({ ...s, compactMedia })),
      setMessageInfoLayout: (messageInfoLayout) => setSettings((s) => ({ ...s, messageInfoLayout })),
      setShortenLongTexts: (shortenLongTexts) => setSettings((s) => ({ ...s, shortenLongTexts })),
      setLongTextChars: (chars) =>
        setSettings((s) => ({ ...s, longTextChars: clamp(chars, LONG_TEXT_CHARS.min, LONG_TEXT_CHARS.max) })),
      setLongTextLines: (lines) =>
        setSettings((s) => ({ ...s, longTextLines: clamp(lines, LONG_TEXT_LINES.min, LONG_TEXT_LINES.max) })),
      setNotifications: (notifications) => setSettings((s) => ({ ...s, notifications })),
      setNotificationPreview: (notificationPreview) => setSettings((s) => ({ ...s, notificationPreview })),
      setTrayBadge: (trayBadge) => setSettings((s) => ({ ...s, trayBadge })),
      setNotificationOpensChat: (notificationOpensChat) => setSettings((s) => ({ ...s, notificationOpensChat })),
      setSendTyping: (sendTyping) => setSettings((s) => ({ ...s, sendTyping })),
      setMicrophone: (microphone) => setSettings((s) => ({ ...s, microphone })),
    }),
    [settings, resolvedTheme, setZoom, stepZoom, wallpaperImage, setWallpaperImage],
  );

  const width = useMemo<SidebarWidthContextValue>(
    () => ({
      width: sidebarWidth,
      setWidth: (next) => setSidebarWidth(clamp(Math.round(next), SIDEBAR_MIN, SIDEBAR_MAX)),
    }),
    [sidebarWidth],
  );

  return (
    <SettingsContext.Provider value={value}>
      <SidebarWidthContext.Provider value={width}>{children}</SidebarWidthContext.Provider>
    </SettingsContext.Provider>
  );
}

interface SidebarWidthContextValue {
  width: number;
  setWidth: (width: number) => void;
}

const SidebarWidthContext = createContext<SidebarWidthContextValue | null>(null);

/** The chat list's width, kept apart from `useSettings` so a resize only
 * re-renders what shows the width. */
export function useSidebarWidth() {
  const value = useContext(SidebarWidthContext);
  if (!value) throw new Error("useSidebarWidth must be used inside SettingsProvider");
  return value;
}

export function useSettings() {
  const value = useContext(SettingsContext);
  if (!value) throw new Error("useSettings must be used inside SettingsProvider");
  return value;
}
