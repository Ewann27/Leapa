/** @type {import('tailwindcss').Config} */
// Colors come from CSS variables (src/styles.css) so all four Leapa themes
// (Obsidian Violet, Midnight Slate, Graphite Amber, Minimal Daylight) switch
// live through `data-theme` on <html>.
export default {
  content: ["./index.html", "./src/**/*.{ts,tsx}"],
  theme: {
    extend: {
      colors: {
        canvas: "var(--c-canvas)",
        surface: "var(--c-surface)",
        panel: "var(--c-panel)",
        line: "var(--c-line)",
        ink: "var(--c-ink)",
        muted: "var(--c-muted)",
        accent: {
          DEFAULT: "var(--c-accent)",
          hover: "var(--c-accent-hover)",
          ink: "var(--c-accent-ink)",
          soft: "var(--c-accent-soft)",
        },
        success: "var(--c-success)",
        warning: "var(--c-warning)",
        danger: "var(--c-danger)",
      },
      fontFamily: {
        sans: ["Inter", "Segoe UI", "system-ui", "sans-serif"],
        display: ["Sora", "Inter", "Segoe UI", "system-ui", "sans-serif"],
      },
      transitionTimingFunction: {
        out: "cubic-bezier(0.22, 1, 0.36, 1)",
      },
    },
  },
  plugins: [],
};
