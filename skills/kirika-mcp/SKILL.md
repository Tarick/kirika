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
- Give each event a fresh `event_id` of 1–128 visible ASCII characters without
  spaces. Reuse it only for a retry with identical arguments.
- To verify playback, call `speech_status` with the returned job `id`, even if
  the response also contains an error. A queued job does not confirm playback.
  Report unavailable tools or delivery failures in chat. Avoid duplicate speech
  when delivery is uncertain.
