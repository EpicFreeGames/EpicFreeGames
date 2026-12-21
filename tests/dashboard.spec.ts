import { expect, test } from "@playwright/test";

const port = Number(Deno.env.get("E2E_PORT") ?? "8300");
const internalPort = Number(Deno.env.get("E2E_INTERNAL_PORT") ?? `${port + 1}`);
const dashOrigin = `http://127.0.0.1:${port}`;
const siteOrigin = `http://localhost:${port}`;
const ingestUrl = `http://127.0.0.1:${internalPort}/v1/imports/epic-games`;

async function signIn(page: import("@playwright/test").Page) {
  await page.goto("/");
  await expect(page).toHaveTitle("Sign in — EpicFreeGames Dashboard");
  await page.getByRole("link", { name: "Sign in with Discord" }).click();
  await expect(page.getByRole("heading", { name: "Pick a dev Discord user" }))
    .toBeVisible();
  await page.getByRole("link", { name: /^Admin/ }).click();
  await expect(page).toHaveURL(`${dashOrigin}/`);
}

test("an admin can sign in and log out", async ({ page }) => {
  await signIn(page);

  await expect(page).toHaveTitle("Games — EpicFreeGames Dashboard");
  await expect(page.getByRole("heading", { name: "Games", exact: true }))
    .toBeVisible();
  await expect(page.getByRole("heading", { name: "Admin notifications" }))
    .toBeVisible();
  await expect(page.getByRole("button", { name: "Enable notifications" }))
    .toBeVisible();

  const logoutRequest = page.waitForRequest((request) =>
    request.method() === "POST" && new URL(request.url()).pathname === "/logout"
  );
  await page.getByRole("button", { name: "Log out" }).click();
  expect((await logoutRequest).headers()["hx-request"]).toBe("true");
  await expect(page).toHaveURL(`${dashOrigin}/sign-in`);
  await expect(page).toHaveTitle("Sign in — EpicFreeGames Dashboard");
});

test("an admin can reject a game and approve the rest of its import", async ({ page, request }) => {
  const imported = await request.post(
    ingestUrl,
    {
      headers: {
        Authorization: "Bearer epicfreegames-e2e-development-ingest-token",
      },
      data: {
        games: [
          {
            name: "A Game To Approve",
            display_name: "A Game To Approve",
            image_url: "https://images.example/approve.jpg",
            path: "/p/a-game-to-approve",
            starts_at: "2035-01-01T00:00:00Z",
            ends_at: "2035-01-08T00:00:00Z",
            prices: [
              { currency: "USD", amount_minor: 2999 },
              { currency: "CLP", amount_minor: 10200 },
            ],
          },
          {
            name: "A Game To Reject",
            display_name: "A Game To Reject",
            image_url: "https://images.example/reject.jpg",
            path: "/p/a-game-to-reject",
            starts_at: "2020-01-01T00:00:00Z",
            ends_at: "2020-01-08T00:00:00Z",
            prices: [{ currency: "USD", amount_minor: 999 }],
          },
          {
            name: "A Game That Is Free",
            display_name: "A Game That Is Free",
            image_url: "https://images.example/free.jpg",
            path: "/p/a-game-that-is-free",
            starts_at: "2020-01-01T00:00:00Z",
            ends_at: "2040-01-08T00:00:00Z",
            prices: [{ currency: "USD", amount_minor: 1999 }],
          },
        ],
      },
    },
  );
  expect(imported.ok()).toBe(true);
  expect(await imported.json()).toEqual({
    created: 3,
    changed: 0,
    unchanged: 0,
  });

  await signIn(page);
  await page.getByRole("link", { name: /3 games pending/ }).click();
  await expect(page).toHaveTitle("Games — EpicFreeGames Dashboard");
  await expect(page.getByRole("heading", { name: "Review import" }))
    .toBeVisible();

  const approvedGame = page.getByRole("article").filter({
    hasText: "A Game To Approve",
  });
  const rejectedGame = page.getByRole("article").filter({
    hasText: "A Game To Reject",
  });
  const freeGame = page.getByRole("article").filter({
    hasText: "A Game That Is Free",
  });
  await expect(approvedGame.getByRole("img", { name: "Epic Games" }))
    .toBeVisible();
  await expect(approvedGame).toContainText("Upcoming");
  await expect(rejectedGame).toContainText("Gone");
  await expect(freeGame).toContainText("Free");
  await expect(approvedGame).toContainText("$29.99");
  await approvedGame.getByText("2 prices").click();
  await expect(approvedGame).toContainText("CLP$10.200");

  await rejectedGame.getByRole("button", { name: "Reject" }).click();
  await expect(rejectedGame).toContainText("Rejected");
  await expect(rejectedGame.getByRole("button", { name: "Approve" }))
    .toHaveCount(0);

  await page.getByRole("button", { name: "Approve remaining games" }).click();
  await expect(approvedGame).toContainText("Approved");
  await expect(rejectedGame).toContainText("Rejected");
  await expect(freeGame).toContainText("Approved");
  await expect(page.getByRole("button", { name: /^Approve/ })).toHaveCount(0);

  await page.reload();
  await expect(approvedGame).toContainText("Approved");
  await expect(rejectedGame).toContainText("Rejected");

  await page.getByRole("link", { name: "Broadcasts" }).click();
  await expect(page).toHaveTitle("Broadcasts — EpicFreeGames Dashboard");
  await expect(page.getByRole("heading", { name: "Ready to send" }))
    .toBeVisible();
  const freeSelection = page.getByRole("checkbox", {
    name: /A Game That Is Free/,
  });
  await expect(freeSelection).toBeChecked();
  await expect(page.getByRole("checkbox", { name: /A Game To Approve/ }))
    .toHaveCount(0);
  await freeSelection.uncheck();
  await page.getByRole("button", { name: "Start broadcast" }).click();
  await expect(page.getByRole("alert")).toContainText(
    "Select at least one game",
  );

  const newlyAvailable = await request.post(
    ingestUrl,
    {
      headers: {
        Authorization: "Bearer epicfreegames-e2e-development-ingest-token",
      },
      data: {
        games: [{
          name: "A Game To Approve",
          display_name: "A Game To Approve",
          image_url: "https://images.example/approve.jpg",
          path: "/p/a-game-to-approve",
          starts_at: "2020-01-01T00:00:00Z",
          ends_at: "2040-01-08T00:00:00Z",
          prices: [{ currency: "USD", amount_minor: 2999 }],
        }],
      },
    },
  );
  expect(newlyAvailable.ok()).toBe(true);

  await page.getByRole("button", { name: "Start broadcast" }).click();
  await expect(page.getByRole("alert")).toContainText("game list changed");
  await expect(page.getByRole("checkbox", { name: /A Game To Approve/ }))
    .toBeChecked();

  const expired = await request.post(
    ingestUrl,
    {
      headers: {
        Authorization: "Bearer epicfreegames-e2e-development-ingest-token",
      },
      data: {
        games: [{
          name: "A Game That Is Free",
          display_name: "A Game That Is Free",
          image_url: "https://images.example/free.jpg",
          path: "/p/a-game-that-is-free",
          starts_at: "2020-01-01T00:00:00Z",
          ends_at: "2020-01-08T00:00:00Z",
          prices: [{ currency: "USD", amount_minor: 1999 }],
        }],
      },
    },
  );
  expect(expired.ok()).toBe(true);

  await page.getByRole("button", { name: "Start broadcast" }).click();
  await expect(page.getByRole("alert")).toContainText("game list changed");
  await expect(page.getByRole("checkbox", { name: /A Game That Is Free/ }))
    .toHaveCount(0);
  await expect(page.getByRole("checkbox", { name: /A Game To Approve/ }))
    .toBeChecked();

  const availableAgain = await request.post(
    ingestUrl,
    {
      headers: {
        Authorization: "Bearer epicfreegames-e2e-development-ingest-token",
      },
      data: {
        games: [
          {
            name: "A Game That Is Free",
            display_name: "A Game That Is Free",
            image_url: "https://images.example/free.jpg",
            path: "/p/a-game-that-is-free",
            starts_at: "2020-01-01T00:00:00Z",
            ends_at: "2040-01-08T00:00:00Z",
            prices: [{ currency: "USD", amount_minor: 1999 }],
          },
          {
            name: "A Game To Approve",
            display_name: "A Game To Approve",
            image_url: "https://images.example/approve.jpg",
            path: "/p/a-game-to-approve",
            starts_at: "2020-01-01T00:00:00Z",
            ends_at: "2040-01-08T00:00:00Z",
            prices: [{ currency: "USD", amount_minor: 2999 }],
          },
        ],
      },
    },
  );
  expect(availableAgain.ok()).toBe(true);
  await page.reload();

  const changedAfterReview = await request.post(
    ingestUrl,
    {
      headers: {
        Authorization: "Bearer epicfreegames-e2e-development-ingest-token",
      },
      data: {
        games: [{
          name: "A Game That Is Free",
          display_name: "A Game That Is Free",
          image_url: "https://images.example/free-v2.jpg",
          path: "/p/a-game-that-is-free",
          starts_at: "2020-01-01T00:00:00Z",
          ends_at: "2040-01-08T00:00:00Z",
          prices: [{ currency: "USD", amount_minor: 1999 }],
        }],
      },
    },
  );
  expect(changedAfterReview.ok()).toBe(true);
  await page.getByRole("button", { name: "Start broadcast" }).click();
  await expect(page.getByRole("alert")).toContainText("game list changed");

  await page.getByRole("checkbox", { name: /A Game To Approve/ }).uncheck();
  await page.getByRole("button", { name: "Start broadcast" }).click();
  await expect(page.getByRole("heading", { name: "Broadcast queued" }))
    .toBeVisible();
  await expect(page.getByText("1 game · 2 destinations")).toBeVisible();
  await expect(page.getByText("1 webhook · 1 message")).toBeVisible();
  await expect(page.getByText("A Game That Is Free", { exact: true }))
    .toBeVisible();
  await expect(page.getByText("A Game To Approve", { exact: true }))
    .toHaveCount(0);
  await expect(page.getByText("$19.99", { exact: true })).toBeVisible();

  const changedAfterQueue = await request.post(
    ingestUrl,
    {
      headers: {
        Authorization: "Bearer epicfreegames-e2e-development-ingest-token",
      },
      data: {
        games: [{
          name: "A Game That Is Free",
          display_name: "Changed After Queue",
          image_url: "https://images.example/free-v3.jpg",
          path: "/p/changed-after-queue",
          starts_at: "2020-01-01T00:00:00Z",
          ends_at: "2040-01-09T00:00:00Z",
          prices: [{ currency: "USD", amount_minor: 4999 }],
        }],
      },
    },
  );
  expect(changedAfterQueue.ok()).toBe(true);
  await page.reload();
  await expect(page.getByText("A Game That Is Free", { exact: true }))
    .toBeVisible();
  await expect(page.getByText("Changed After Queue", { exact: true }))
    .toHaveCount(0);
  await expect(page.locator('img[src="https://images.example/free-v2.jpg"]'))
    .toBeVisible();
  await expect(page.getByText("$19.99", { exact: true })).toBeVisible();
  await expect(page.getByText("$49.99", { exact: true })).toHaveCount(0);
});

test("an admin can undo a review and rename a game", async ({ page, request }) => {
  const imported = await request.post(
    ingestUrl,
    {
      headers: {
        Authorization: "Bearer epicfreegames-e2e-development-ingest-token",
      },
      data: {
        games: [{
          name: "A Game To Rename",
          display_name: "A Game To Re...",
          image_url: "https://images.example/rename.jpg",
          path: "/p/a-game-to-rename",
          starts_at: "2035-01-01T00:00:00Z",
          ends_at: "2035-01-08T00:00:00Z",
          prices: [{ currency: "USD", amount_minor: 999 }],
        }],
      },
    },
  );
  expect(imported.ok()).toBe(true);

  await signIn(page);
  const game = page.getByRole("article").filter({
    hasText: "A Game To Rename",
  });
  await game.getByRole("button", { name: "Approve" }).click();
  await expect(game).toContainText("Approved");

  await game.getByRole("button", { name: "Undo" }).click();
  await expect(game).not.toContainText("Approved");
  await game.getByRole("button", { name: "Reject" }).click();
  await expect(game).toContainText("Rejected");
  await game.getByRole("button", { name: "Undo" }).click();
  await expect(game.getByRole("button", { name: "Approve" })).toBeVisible();

  await game.getByText("Edit name").click();
  await game.getByRole("textbox", { name: "Name" }).fill("Renamed Game");
  await game.getByRole("button", { name: "Save" }).click();
  await expect(game.getByRole("heading", { name: "Renamed Game" }))
    .toBeVisible();

  await game.getByText("Edit name").click();
  await game.getByRole("textbox", { name: "Name" }).fill("");
  await game.getByRole("button", { name: "Save" }).click();
  await expect(game.getByRole("heading", { name: "A Game To Re..." }))
    .toBeVisible();
});

test("an admin can look up a server by its ID or a user ID", async ({ page }) => {
  await signIn(page);
  await page.getByRole("link", { name: "Support" }).click();
  await expect(page).toHaveTitle("Support — EpicFreeGames Dashboard");

  const search = page.getByRole("searchbox", { name: "Server or user ID" });
  await search.fill("500000000000000001");
  await search.press("Enter");
  await page.getByRole("region", { name: "Servers" })
    .getByRole("link", { name: "200000000000000001" })
    .click();

  await expect(page.getByRole("heading", { name: "200000000000000001" }))
    .toBeVisible();
  await expect(page.getByText("300000000000000001")).toBeVisible();
  await expect(page.getByText("Failed 404 Unknown Webhook")).toBeVisible();
  await expect(page.getByText("/set channel")).toBeVisible();
  await expect(page.getByText("/free")).toBeVisible();
  await page.getByRole("link", { name: "Config only" }).click();
  await expect(page.getByText("/set channel")).toBeVisible();
  await expect(page.getByText("/free")).toHaveCount(0);

  await search.fill("999");
  await search.press("Enter");
  await expect(page.getByText("Nothing found")).toBeVisible();
});

test("an admin can see how finished broadcasts went", async ({ page }) => {
  await signIn(page);
  await page.getByRole("link", { name: "Broadcasts" }).click();

  const history = page.getByRole("region", { name: "History" });
  const finished = history.getByRole("row").nth(1);
  await expect(finished.getByRole("cell").nth(2)).toHaveText("1");
  await expect(finished.getByRole("cell").nth(3)).toHaveText("1");
});

test("a non-admin cannot sign in", async ({ page }) => {
  await page.goto("/sign-in");
  await page.getByRole("link", { name: "Sign in with Discord" }).click();

  const callback = page.waitForResponse((response) =>
    new URL(response.url()).pathname === "/auth/callback"
  );
  await page.getByRole("link", { name: /^Not Admin/ }).click();

  expect((await callback).status()).toBe(403);
});

test("browser back and forward after boosted navigation keep the full layout", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await signIn(page);
  await page.getByRole("link", { name: "Broadcasts" }).click();
  await expect(page).toHaveTitle("Broadcasts — EpicFreeGames Dashboard");

  await page.goBack();
  await expect(page).toHaveTitle("Games — EpicFreeGames Dashboard");
  await expect(page.getByRole("link", { name: "Broadcasts" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Log out" })).toBeVisible();

  await page.goForward();
  await expect(page).toHaveTitle("Broadcasts — EpicFreeGames Dashboard");
  await expect(page.getByRole("link", { name: "Games" })).toBeVisible();
});

test("public site host serves the static site and game redirects", async ({ page, request }) => {
  const siteResponse = await page.goto(`${siteOrigin}/`);
  expect(siteResponse?.status()).toBe(200);
  await expect(page.locator("body")).toContainText(/EpicFreeGames/i);

  await signIn(page);
  const nameForm = page.getByRole("article").filter({
    hasText: "Changed After Queue",
  }).locator('form[action^="/games/"][action*="/name"]');
  const action = await nameForm.getAttribute("action");
  const gameId = action?.match(/^\/games\/([^/]+)\/name/)?.[1];
  expect(gameId).toBeTruthy();

  const redirect = await request.get(`${siteOrigin}/r/web/${gameId}`, {
    maxRedirects: 0,
  });
  expect(redirect.status()).toBe(302);
  expect(redirect.headers()["location"]).toBe(
    "https://epicgames.com/p/changed-after-queue",
  );

  const missingRedirect = await request.get(`${siteOrigin}/r/web/nonexistent`, {
    maxRedirects: 0,
  });
  expect(missingRedirect.status()).toBe(404);
});
