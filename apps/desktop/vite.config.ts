import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Tauri expects a fixed dev port and no auto-open during `tauri dev`.
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
  },
  envPrefix: ["VITE_", "TAURI_ENV_"],
  build: {
    target: "es2022",
    outDir: "dist",
    rolldownOptions: {
      output: {
        strictExecutionOrder: true,
        codeSplitting: {
          includeDependenciesRecursively: false,
          groups: [
            { name: "vendor", test: /[\\/]node_modules[\\/]/ },
            { name: "services", test: /[\\/]src[\\/](?:daemon|fixtures|review|sources)[\\/]/ },
            { name: "settings", test: /[\\/]src[\\/]ui[\\/]views[\\/]settings[\\/]/, priority: 1 },
            { name: "views", test: /[\\/]src[\\/]ui[\\/]views[\\/]/ },
          ],
        },
      },
    },
  },
});
