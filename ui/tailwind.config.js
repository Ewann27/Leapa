/** @type {import('tailwindcss').Config} */
export default {
  content: ["./index.html", "./src/**/*.{ts,tsx}"],
  theme: {
    extend: {
      colors: {
        canvas: "#0b0e14",
        ink: "#e6e8ee",
        accent: "#3b82f6",
      },
    },
  },
  plugins: [],
};
