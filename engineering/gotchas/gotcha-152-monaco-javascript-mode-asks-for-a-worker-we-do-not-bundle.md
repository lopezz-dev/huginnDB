---
id: 152
type: gotcha
status: active
date: 2026-12-16
tags: [monaco]
related: [9, 151]
supersedes: []
superseded_by: null
amends: []
---

# Gotcha #152: Monaco's `javascript` language asks for the TypeScript worker as soon as a model exists, and the generic editor worker cannot stand in for it

An editable Monaco model in `javascript` makes the language's mode request a TypeScript language-service worker straight away (diagnostics first). The app's `MonacoEnvironment.getWorker` bundles only the editor and JSON workers and hands back the generic editor worker for any other label, which cannot load the TypeScript service and throws on every request. `monaco-setup.ts` turns off every worker-backed JavaScript feature, so the mode never asks.

**Trap:** an editable `javascript` editor throws `Cannot read properties of undefined (reading 'toUrl')` from `FileAccessImpl.toUri` as uncaught errors and unhandled rejections, repeatedly, while highlighting looks fine.

## Detail

- **Symptom:** `Uncaught Error: Cannot read properties of undefined (reading 'toUrl')` from `monaco-editor/esm/vs/base/common/network.js`, by way of `EditorSimpleWorker.$loadForeignModule`, every time the model changes. Highlighting is unaffected, so nothing looks broken on screen. Seen on the script tab (ADR #151), the first editable JavaScript editor in the app, with `monaco-editor` 0.52.2.
- **Cause:** `monaco.languages.typescript` registers its providers (diagnostics, completion, hovers …) for `javascript` and `typescript` by default. Each of them reaches the language service through a web worker created with the label `typescript`/`javascript`. With the ESM build, `getWorker` has to return `ts.worker` for that label. The generic `editor.worker` tries to load the service as a foreign module through an AMD-style `toUrl` that does not exist in an ESM bundle.
- **What to do:** `src/lib/monaco/monaco-setup.ts` calls `javascriptDefaults.setModeConfiguration` with every feature off, before any model exists. Highlighting is Monarch's and keeps working. If JavaScript IntelliSense is ever wanted, bundle `monaco-editor/esm/vs/language/typescript/ts.worker?worker` and return it for the `typescript` and `javascript` labels instead. That costs several MB of worker; weigh it first.
- **Retire when:** the TypeScript worker is bundled, or Monaco stops starting a language service for a language nobody configured.
