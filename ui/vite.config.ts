import { defineConfig } from "vite";

// `--mode setup` builds the setup window, which goes into its own exe.
export default defineConfig(({ mode }) => {
  const setup = mode === "setup";
  return {
    clearScreen: false,
    server: {
      port: 5173,
      strictPort: true,
    },
    build: {
      outDir: setup ? "dist-setup" : "dist",
      emptyOutDir: true,
      target: "es2022",
      minify: "esbuild" as const,
      rollupOptions: { input: setup ? "setup.html" : "index.html" },
    },
  };
});
