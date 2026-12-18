/**
 * `animate-brand-flash` is a decision, not a decoration — convention #61.
 *
 * The token sat almost unused for a long time ("a vocabulary written and then
 * not spoken", ROADMAP → Fit and finish), and the fix was not to sprinkle it:
 * a pulse means "this, here, just happened", and it is worth showing only
 * where the screen would otherwise look identical whether the thing happened
 * or not. So every consumer is listed below with the reason it qualifies, and
 * a new one fails here until its author has made that call in writing — the
 * same classification shape as `discardGuard.contract.test.ts`.
 *
 * The second half pins the reduced-motion fallback. The global
 * `prefers-reduced-motion` rule in `src/index.css` collapses every animation
 * to 0.001ms, which on its own erases the pulse — and with it the only
 * "stored, not just typed" signal an in-place write has. The fallback turns it
 * into a static tint instead; this keeps a later CSS tidy-up from deleting it
 * as dead weight.
 */

import { describe, expect, it } from "vitest";
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join, relative, sep } from "node:path";

const ROOT = "src";

/** Files that apply the class, and what each pulse confirms. */
const CONSUMERS: Record<string, string> = {
  "components/grid/GridRow.tsx":
    "an inline cell edit was stored: the typed value and the stored one look the same",
  "components/grid/DocumentListView.tsx":
    "the same write in the document list view, on the one field line that changed",
  "components/settings/sections/PrefRow.tsx":
    "a jump from search or the palette landed on this preference, off-screen until now",
};

/** The class inside a double-quoted string — a className, not a comment. */
const IN_CLASS_STRING = /"[^"\n]*\banimate-brand-flash\b[^"\n]*"/;

function sourceFiles(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) return sourceFiles(path);
    if (!/\.tsx?$/.test(name) || /\.test\.tsx?$/.test(name)) return [];
    return [path];
  });
}

/** The bodies of every `@media (prefers-reduced-motion: reduce)` block. */
function reducedMotionBlocks(css: string): string[] {
  const blocks: string[] = [];
  const opener = /@media\s*\(prefers-reduced-motion:\s*reduce\)\s*\{/g;
  for (let m = opener.exec(css); m; m = opener.exec(css)) {
    let depth = 1;
    let i = opener.lastIndex;
    while (depth > 0 && i < css.length) {
      if (css[i] === "{") depth++;
      else if (css[i] === "}") depth--;
      i++;
    }
    blocks.push(css.slice(opener.lastIndex, i - 1));
  }
  return blocks;
}

describe("animate-brand-flash", () => {
  it("is used only where a pulse has been decided on", () => {
    const users = sourceFiles(ROOT)
      .filter((path) => IN_CLASS_STRING.test(readFileSync(path, "utf8")))
      .map((path) => relative(ROOT, path).split(sep).join("/"))
      .sort();
    expect(users).toEqual(Object.keys(CONSUMERS).sort());
  });

  it("keeps a static fallback under prefers-reduced-motion", () => {
    const css = readFileSync(join(ROOT, "index.css"), "utf8");
    const fallback = reducedMotionBlocks(css).some((block) =>
      /\.animate-brand-flash\s*\{[^}]*background-image\s*:/.test(block),
    );
    expect(fallback).toBe(true);
  });
});
