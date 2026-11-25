// The window on the macOS host (`script/test-macos.sh` runs this with
// `nsh test --target macos`), on a small repository the script makes:
// `a.txt` changed, `notes.md` new, two commits, the last with a tag and a
// branch of its own. `open(".")` starts the
// Rust root (`nsh.json` "root"), which finds the repository and its own
// store through `REVDELTA_PROJECT` and `REVDELTA_STORE`.
import { expect, open, test } from "nsh/test";

const window = { width: 1280, height: 800, platform: "macos" } as const;

test("lists the changes and shows a diff", async () => {
  const app = await open(".", window);
  await app.waitFor("id:change-u-a.txt");
  await app.waitFor("id:change-u-notes.md");
  await app.press("id:change-u-a.txt");
  await app.waitFor("text:Unstaged");
  expect(app.texts()).toContain("a.txt");
});

test("stages a file from its row", async () => {
  const app = await open(".", window);
  await app.press("id:change-u-notes.md >> label:Stage");
  await app.waitFor("id:change-s-notes.md");
  await app.press("id:change-s-notes.md >> label:Unstage");
  await app.waitFor("id:change-u-notes.md");
});

test("switches tabs with the keyboard", async () => {
  const app = await open(".", window);
  await app.keyboard.press("mod+3");
  await app.waitFor("text:second commit");
  await app.press("id:commit-1");
  await app.waitFor("text:first commit");
  await app.keyboard.press("mod+2");
  await app.waitFor("id:tree-a.txt");
  await app.keyboard.press("mod+1");
  await app.waitFor("id:change-u-a.txt");
});

test("tags a commit from the history", async () => {
  const app = await open(".", window);
  await app.keyboard.press("mod+3");
  await app.press("id:commit-1");
  await app.press("text:New Tag…");
  await app.type("id:tag-name", "v0.1.0");
  await app.press("text:Create Tag");
  await app.waitFor("text:v0.1.0");
});

test("names the refs a commit row has no room for", async () => {
  const app = await open(".", window);
  await app.keyboard.press("mod+3");
  await app.hover("id:more-refs-0");
  await app.waitFor("text:side");
});

test("searches names and text", async () => {
  const app = await open(".", window);
  await app.keyboard.press("shift+mod+f");
  await app.type("id:search-field", "hello");
  await app.waitFor("id:search-file-0");
  await app.keyboard.press("down");
  await app.waitFor("text:notes.md");
});

test("opens the terminal in the project", async () => {
  const app = await open(".", window);
  await app.press("label:Terminal");
  await app.waitFor("id:terminal");
  // Each key reaches the shell once: the hidden input empties after it.
  await app.type("id:terminal-input", "abc");
  expect((app.value("id:terminal-input") ?? "").replace(/\u200B/g, "")).toBe("");
  await app.press("id:terminal-hide");
});

test("opens and closes the New Tab page", async () => {
  const app = await open(".", window);
  await app.keyboard.press("mod+t");
  await app.waitFor("id:new-tab-filter");
  await app.keyboard.press("mod+w");
  await app.waitFor("id:change-u-a.txt");
});
