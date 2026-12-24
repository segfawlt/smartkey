# Linux Three-Layer Dictionary Package Split

Durable lessons from the dictionary repository split handoff:

- Ship Linux packaging in three layers: core CLI (`smartkey`), input-method adapter (`fcitx5-smartkey` or `ibus-smartkey`), and standalone language packs (`smartkey-dict-en`, `smartkey-dict-vi`).
- Require `smartkey-dict-en` for English sessions and keep `smartkey-dict-vi` optional so users install only needed languages.
- Never run background dictionary auto-updates inside the daemon or input-method adapter; package managers and explicit `smartkey dict` commands own pack updates.
- Keep user-installed packs under `~/.local/share/smartkey/dicts/` shadowing system packs under `/usr/share/smartkey/dicts/` without modifying package-managed files.
