---
name: kirika-mcp
description: Use Kirika MCP only when the user explicitly requests a voice notification or spoken update, such as “announce the test result aloud.” Ordinary progress reports, setup questions, and work on speech features stay silent.
---

# Kirika voice notifications

Check the user's request before calling any Kirika tool. “Let me know when
it's done” alone means a chat update. If speech wasn't requested, stay silent.
Honor the requested events and duration. Stop on cancellation and never carry
a one-time request over to another task.

When the requested event occurs, call the `kirika` server's `speak` tool once.
Use one short sentence in the user's language. Omit secrets, private details,
raw logs, file paths and control tags. Keep the full result in chat.

- Use the configured default voice unless the user names one. Check a requested
  voice with `list_voices` and use its exact name in `voice` if available.
- Before using an emotion, another expressive control or a profile, call
  `voice_capabilities` with the same `voice` and `profile` you plan to use,
  or `{}` for the default. Never probe support by calling `speak`.
- Match the user's intent to an exact value in `emotion.supported`, e.g.
  “angry” → `anger`, “sad” → `sadness`, “excited” → `enthusiasm`. For
  `sfx`, `style`, `pitch` and `speed`, use the corresponding returned list.
  Only substitute a different tone or voice with the user's permission.
- If a requested tone is unavailable or `profile.compatible` is false, report
  the limitation in chat. Skip speech if the user required that delivery.
  Otherwise use the same voice with plain delivery. Omit the profile too,
  since it can reapply an omitted emotion. Preserve explicit volume or use
  the returned `profile.volume` when dropping a profile.
- If discovery is unavailable, use plain delivery without expressive controls
  or profiles only if the requested voice and delivery allow it. Report the
  problem in chat.
- Give each event a fresh `event_id` of 1–128 visible ASCII characters without
  spaces. Reuse it only for a retry with identical arguments.
- To verify playback, call `speech_status` with the returned job `id`, even if
  the response also contains an error. A queued job does not confirm playback.
  Report unavailable tools or delivery failures in chat. Avoid duplicate speech
  when delivery is uncertain.
