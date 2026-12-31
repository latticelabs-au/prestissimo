# Vendored code

These files are copied from [snowlark](https://github.com/snowlark-browser/snowlark)
(`crates/snowlark-media/src`), licensed under the Mozilla Public License 2.0, and stay under it.
Only `src/win/playready.rs` has changes of our own, listed below:

- `src/cenc.rs`
- `src/fmp4.rs`
- `src/win/playready.rs`
- `src/win/protected_source.rs`

`src/win/mod.rs` keeps snowlark's `ensure_com` (MPL-2.0); `src/win/playready_service.rs` is a
stand-in for the one function the vendored files call from snowlark's service module. Every
file in this crate is under MPL-2.0, including those two; the rest of prestissimo is AGPL-3.0-only.

Changes made to the vendored files (MPL-2.0 asks for them to be stated):

- `src/win/playready.rs`, `protected_engine`: a new `endpoint` parameter, the Windows id of the
  audio output the engine plays on, given to the media engine through
  `IMFMediaEngineAudioEndpointId::SetAudioEndpointId` right after it is created (the media engine
  ignores the renderer's `MF_AUDIO_RENDERER_ATTRIBUTE_ENDPOINT_ID`, which is also still set), and a
  one-line `default_key_id: None` in one of its tests. The engine is built inside that function,
  so the endpoint cannot be set from outside it. Its tests gain one more, ignored like the others
  (run by hand): `protected_engine_on_an_output_named_by_its_id`, which builds the engine for the
  default output named by its id. Keep all three when taking a newer copy from snowlark.
