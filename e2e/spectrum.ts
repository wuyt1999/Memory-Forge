import type { Page } from "@playwright/test";

export async function dragSpectrum(page: Page, from: number, to: number) {
  const cells = page.locator('[data-testid="dna-track"] > button');
  const firstBox = await cells.nth(from).boundingBox();
  const lastBox = await cells.nth(to).boundingBox();
  if (!(firstBox && lastBox)) {
    throw new Error("spectrum cells not laid out");
  }
  await page.mouse.move(firstBox.x + firstBox.width / 2, firstBox.y + firstBox.height / 2);
  await page.mouse.down();
  await page.mouse.move(lastBox.x + lastBox.width / 2, lastBox.y + lastBox.height / 2, { steps: 8 });
  await page.mouse.up();
}
