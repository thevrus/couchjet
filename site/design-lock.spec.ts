import { test, expect } from "@playwright/test";

const envUrl = (
  globalThis as { process?: { env: Record<string, string | undefined> } }
).process?.env.URL;
test.use({ baseURL: envUrl });
const PAGES = ["/", "/install", "/guides", "/guides/ps5-remote-play-on-mac"];
const VIEWPORTS = [
  { width: 390, height: 844 },
  { width: 1440, height: 900 },
];

// The gloss shader picks random seeds per visit (src/lib/gloss.ts), so the
// hero backdrop can never match itself pixel-for-pixel. Mask the canvases;
// everything else must match exactly. Recorded in PERF.md.
const glossMask = (page: import("@playwright/test").Page) =>
  page.locator("canvas[data-gloss]");

for (const path of PAGES) {
  for (const vp of VIEWPORTS) {
    test(`${path} @ ${vp.width}`, async ({ page }) => {
      await page.setViewportSize(vp);
      await page.goto(path, { waitUntil: "networkidle" });
      // Scroll to trigger lazy content, then wait for fonts and images.
      // Wait for images while still at the bottom: a lazy image near the
      // end can be cancelled if we jump back to the top first.
      await page.evaluate(async () => {
        for (let y = 0; y < document.body.scrollHeight; y += 300) {
          window.scrollTo(0, y);
          await new Promise((r) => setTimeout(r, 120));
        }
      });
      await page.waitForFunction(
        () => [...document.images].every((i) => i.complete),
        undefined,
        { timeout: 20000 },
      );
      await page.evaluate(() => window.scrollTo(0, 0));
      await page.evaluate(() => document.fonts.ready);
      // Let deferred animation JS (idle-loaded Motion) start and settle.
      await page.waitForTimeout(1500);
      await expect(page).toHaveScreenshot({
        fullPage: true,
        animations: "disabled",
        maxDiffPixelRatio: 0.001,
        mask: await glossMask(page).all(),
      });
    });
  }
}

// Interactions that must keep working (see PERF.md). These are native
// <details> toggles plus the copy button; Motion only animates them.
test.describe("interactions", () => {
  test("download menu opens", async ({ page }) => {
    await page.goto("/", { waitUntil: "networkidle" });
    await page.locator("details.dl summary").first().click();
    await expect(page.locator("details.dl").first()).toHaveAttribute("open", "");
  });

  test("faq opens", async ({ page }) => {
    await page.goto("/", { waitUntil: "networkidle" });
    await page.locator("details.faq summary").first().click();
    await expect(page.locator("details.faq").first()).toHaveAttribute("open", "");
  });

  test("copy code button responds", async ({ page }) => {
    await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
    await page.goto("/install/mac", { waitUntil: "networkidle" });
    const btn = page.locator(".copy-code button.copy").first();
    await btn.click();
    await expect(page.locator(".copy-code [aria-live]").first()).toHaveText("Copied");
  });
});
