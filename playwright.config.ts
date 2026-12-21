import { defineConfig, devices } from "@playwright/test";

const chromiumExecutablePath = Deno.env.get(
  "PLAYWRIGHT_CHROMIUM_EXECUTABLE",
);
const port = Number(Deno.env.get("E2E_PORT") ?? "8300");

export default defineConfig({
  testDir: "./tests",
  workers: 1,
  timeout: 20_000,
  use: {
    baseURL: `http://127.0.0.1:${port}`,
    trace: "retain-on-failure",
    screenshot: "only-on-failure",
  },
  projects: [
    {
      name: "chromium",
      use: {
        ...devices["iPhone 13"],
        browserName: "chromium",
        launchOptions: chromiumExecutablePath
          ? { executablePath: chromiumExecutablePath }
          : undefined,
      },
    },
  ],
  webServer: {
    command: "scripts/e2e-server.sh",
    url: `http://127.0.0.1:${port}/health`,
    reuseExistingServer: false,
    timeout: 180_000,
    gracefulShutdown: { signal: "SIGTERM", timeout: 10_000 },
  },
});
