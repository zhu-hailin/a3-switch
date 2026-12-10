/** @type {import('tailwindcss').Config} */
export default {
  content: ["./index.html", "./src/**/*.{ts,tsx}"],
  theme: {
    extend: {
      colors: {
        surface: {
          DEFAULT: "var(--surface)",
          card: "var(--surface-card)",
          hover: "var(--surface-hover)",
        },
        accent: "var(--accent)",
        ink: {
          DEFAULT: "var(--ink)",
          muted: "var(--ink-muted)",
          faint: "var(--ink-faint)",
        },
      },
      borderRadius: {
        card: "14px",
      },
    },
  },
  plugins: [],
};
