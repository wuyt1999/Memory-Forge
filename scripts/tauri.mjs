// Route the original development shortcut through the same isolated profile.
// Preserve the upstream Tauri CLI for packaging and other commands.
if (process.argv[2] === "dev") {
  await import("./lab.mjs");
} else {
  await import("@tauri-apps/cli/tauri.js");
}
