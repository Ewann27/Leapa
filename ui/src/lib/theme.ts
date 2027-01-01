// Theme ids mirror assets/brand/Themes.dc.html; palettes live in styles.css.
export type ThemeId = "obsidian-violet" | "midnight-slate" | "graphite-amber" | "minimal-daylight";

export type ThemeInfo = {
  id: ThemeId;
  name: string;
  swatch: [string, string, string]; // canvas, accent, ink
};

export const THEMES: ThemeInfo[] = [
  { id: "obsidian-violet", name: "Obsidian Violet", swatch: ["#09090B", "#8B5CF6", "#F4F4F5"] },
  { id: "midnight-slate", name: "Midnight Slate", swatch: ["#0B1120", "#60A5FA", "#F1F5F9"] },
  { id: "graphite-amber", name: "Graphite Amber", swatch: ["#111111", "#F5B942", "#F5F5F4"] },
  { id: "minimal-daylight", name: "Minimal Daylight", swatch: ["#FAFAFA", "#6D28D9", "#18181B"] },
];

export const DEFAULT_THEME: ThemeId = "obsidian-violet";

export function applyTheme(id: ThemeId) {
  document.documentElement.dataset.theme = id;
}
