# HTTP API

Start [the service](notifications.md#run-the-http-service) before making requests. It listens on `127.0.0.1:8765` by default. For network access, see [remote playback](remote.md).

## Send a notification

Every endpoint requires `Authorization: Bearer <token>`. Local setup, headless setup and `serve` create a private token file if needed. The CLI and MCP adapter read it automatically. The following example uses curl and `jq`. It passes the authorization header through stdin, submits one job and looks up its state.

```sh
kirika_url=http://127.0.0.1:8765
token_file="${XDG_CONFIG_HOME:-$HOME/.config}/kirika/token"

kirika_http() {
  printf 'Authorization: Bearer %s\n' "$(cat "$token_file")" |
    curl --noproxy '*' -sS -H @- "$@"
}

kirika_http "$kirika_url/ready" | jq .
kirika_http "$kirika_url/v1/voices" | jq .
receipt=$(kirika_http "$kirika_url/v1/speak" \
  -H 'Content-Type: application/json' \
  -H 'Idempotency-Key: build-42-complete' \
  --data '{"text":"The build finished."}')
printf '%s\n' "$receipt"
job_id=$(printf '%s\n' "$receipt" | jq -er '.id') &&
  kirika_http "$kirika_url/v1/jobs/$job_id" | jq .
```

## Endpoints

| Endpoint | Behavior |
| --- | --- |
| `GET /health` | The HTTP process is responding and identifies its mode. |
| `GET /ready` | Returns `200` when ready and `503` during warm-up or an outage. Check `model`, `voice`, `fallback_cache` and `audio` for the cause. Live mode includes the default model ID and family, registered model count, resident model limit, device and backend. |
| `GET /v1/voices` | Returns `voices` and `default_voice`. With multiple registered models, `details` maps each public name to its model ID, family, source and supported expressive controls. Requests still select only a `voice`. No recordings, paths or transcripts are sent. |
| `GET /v1/voices/capabilities` | [Check accepted delivery values](#check-voice-capabilities) for one voice, optionally with a delivery profile. |
| `POST /v1/speak` | `202` confirms queue admission. Send nonempty plain `text` and any [optional speech settings](notifications.md#voices-and-delivery). The entire JSON body is limited to 16 KiB. |
| `POST /v1/speak/stream` | Send the same JSON to stream raw PCM. Set `X-Kirika-Playback: both` to include server playback. The default for this endpoint is `client`. |
| `POST /v1/jobs/{id}/playback` | Confirm client playback for a stream requested with `X-Kirika-Ack: 1`. Returns the final job. |
| `GET /v1/jobs/{id}` | Returns the state, timings, `error`, `diagnostic` and `fallback_played`. An unknown or evicted ID returns `404`. |
| `GET /v1/queue` | Lists active and pending jobs, queue estimates, profiles, mute and quiet-hours status. |
| `POST /v1/jobs/{id}/cancel` | Cancels one job. Repeating a cancellation returns its receipt. Other terminal states return `409`. |
| `POST /v1/stop` | Cancels active and pending jobs and returns the number cancelled. |
| `POST /v1/mute`, `POST /v1/unmute` | Mute with `{}` indefinitely or `{"seconds":1800}` for a fixed interval. Unmute takes no body. |
| `POST /v1/warmup` | Requests a model load and returns `202`. Poll `/ready` for `model: ready` or `simulated`. |

A successful job moves through `queued` → `synthesizing` → `playing` → `played`. Check the same job ID again if playback is still in progress. In live mode, `played` means the PipeWire player finished draining the audio. A failed job ends in `failed` even when its error announcement played successfully. Terminal states also include `streamed`, `cancelled` and `expired`. The optional `diagnostic` gives a stable reason, such as `superseded`, `server_playback_failed` or `confirmation_timeout`.

## Check voice capabilities

Use the authenticated helper above to check the default voice, a named voice or a profile before sending speech.

```sh
kirika_http "$kirika_url/v1/voices/capabilities" | jq .
kirika_http "$kirika_url/v1/voices/capabilities?voice=reader" | jq .emotion
kirika_http "$kirika_url/v1/voices/capabilities?profile=success&voice=reader" | jq .profile
```

The explicit `voice` takes precedence over the profile voice, then the server default. The lookup uses the catalog loaded at startup. It does not inspect message text or predict Kokoro's language selection. A Qwen Base voice with only an angry recording in addition to its base might return

```json
{
  "voice": "reader", "model": "qwen3-tts",
  "emotion": {"method": "reference", "supported": ["anger"]},
  "sfx": [], "style": [], "pitch": [], "speed": []
}
```

Use the exact names in `emotion.supported` and the other arrays. Empty arrays mean no values are accepted. The method describes how Kirika requests expression (`tag`, `reference`, `instruction` or `null` for models without emotion control). The simulator accepts Higgs controls. Actual expressiveness varies with the model, voice and text.

With `profile`, the response also includes a `profile` object with its name, inherited expressive settings, effective volume and `compatible`. A false value means the selected voice rejects one or more inherited settings before any explicit control overrides. This check only covers delivery controls.

Invalid or duplicate parameters return `400`. An unknown profile, unknown voice or unavailable voice returns `422`. Capability requests never create a job or play an error.

## Stream audio over HTTP

A new stream returns `200` with `X-Kirika-Job-Id` and `Content-Type: audio/pcm; rate=24000; channels=1; format=s16le`. The body is headerless, little-endian signed 16-bit mono PCM. Use `X-Kirika-Playback: file` for a silent export stream without confirmation. An admitted invalid request streams the cached explanation with status `400` or `422`. Rejected requests and duplicate receipts use JSON. Check the content type before feeding bytes to a player. Disable response buffering on any reverse proxy.

Without a confirmation request, successful delivery ends in `streamed`. Kirika clients request confirmation with `X-Kirika-Ack: 1` for audible streams. After the response ends and the player exits, send `{"played":true}` or `{"played":false}` to the playback endpoint. The shared queue waits after the stream ends for the larger of 70 seconds and the audio duration plus 10 seconds. Per-clip player drain and stream flush operations are bounded to 70 seconds. A missing or negative confirmation fails the job. A negative confirmation can include `"diagnostic":"client_playback_failed"` or `"diagnostic":"stream_interrupted"`. Early, duplicate and unexpected confirmations return `409`.

## Retry a notification safely

Use a unique event key for each notification. The same key works across the HTTP `Idempotency-Key` header, CLI `--event-id` and MCP `event_id`. It accepts 1–128 visible ASCII characters without spaces. An identical retry returns the original job's ID and current state without repeating speech or streaming audio again. Changing the text, voice, playback destination or any delivery setting under that key returns `409`. Keep omitted settings omitted on retries.

The server retains active and pending jobs and the most recent 256 terminal jobs in memory. A key can create a new notification once its job leaves history or the server restarts. A failed, cancelled or expired job still owns its key while it remains in history. Use a new key when intentionally submitting it again. Status responses and logs omit the submitted text.

## Cached errors

| HTTP response | What happens |
| --- | --- |
| `400` malformed JSON or `422` invalid message | If admitted, Kirika returns an error and a job ID, then queues a spoken explanation. Check the ID for `fallback_played`. |
| `400` invalid retry key, `401` missing or invalid token, `403` browser `Origin` header | Rejected silently. Check the key, token or request headers. |
| `413` body too large or `415` wrong media type | Shorten the request or send `Content-Type: application/json`. |
| `423` muted or quiet hours | No audible job is created. The `error` field identifies the reason. |
| `429` queue full or `503` unavailable | No new job is created. Wait for capacity or readiness before retrying. |

To try the error path using the shell function above, submit a blank message. **Live mode speaks the error aloud.**

```sh
kirika_http "$kirika_url/v1/speak" -H 'Content-Type: application/json' \
  --data '{"text":" "}' | jq .
```

Kirika plays **“I cannot recognize the text”** followed by a safe English diagnostic. If the detail exceeds ten seconds (240,000 frames at 24 kHz), Kirika discards the entire detail and plays **“the error is too big to read, but is logged”**. Ordinary notifications can run longer. Kirika splits long text at sentence boundaries where possible.

The cache contains both phrases and five fixed diagnostics. It uses the default voice, with `af_heart` for English diagnostics when a non-English Kokoro voice is selected. This lets Kirika explain a synthesis failure even when the worker has stopped. A valid but unlisted voice returns `422` with `unknown_voice` and uses the same error queue. If audio output fails, `fallback_played` stays false. Kirika checks for device recovery and restarts a failed worker for subsequent jobs. It never automatically repeats interrupted speech.
