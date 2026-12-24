# FUTO Android Upstream Traps and Scoped Storage

Durable lessons from evaluating FUTO Keyboard and Android IME integration:

- Audit upstream `Combiner` backspace handling carefully because empty-buffer deletes and `InputPointers` desynchronization corrupt composing text.
- Do not reuse `TokenMix` directly for Vietnamese input because it strips diacritics before scoring and breaks tone fidelity.
- Verify that `main_vi.dict` is bundled or explicitly downloaded, since upstream builds omit Vietnamese main dictionaries by default.
- Treat `revertCommit` and `mIsResumed` as stateful lifecycle boundaries that must reset on cursor jumps, focus changes, and editor switches.
- Use Android Scoped Storage via `DocumentsProvider` for user dictionary export and import instead of raw external storage paths.
