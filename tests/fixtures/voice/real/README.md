# Real Voice Corpus Fixture

This directory is the checked-in seed for the L10 real-spoken command corpus.
The current repository fixture contains hand-curated command metadata that
covers the required phenomena, but it does not claim to include human-spoken
audio yet. Cases marked `pending_human_recording` are reported as structured
unavailable rows by the default tests so CI does not require private microphone
recordings.

Human recordings can be added later by setting `recording_status` to
`human_spoken`, adding a WAV file relative to this directory, and recording its
checksum in `manifest.json`.
