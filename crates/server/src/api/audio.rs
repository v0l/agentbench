use super::*;

/// OpenAI's speech to text, answered with Whisper on this machine. Takes a multipart form with a
/// `file` (WAV) and optionally `model`; answers `{"text": "..."}`.
pub(super) async fn transcribe(
    State(api): State<Api>,
    mut form: axum::extract::Multipart,
) -> Result<Json<serde_json::Value>, Failure> {
    let (mut wav, mut asked, mut extra) = (None, String::new(), Vec::new());
    while let Some(field) = form.next_field().await.map_err(|e| bad(e.to_string()))? {
        match field.name().unwrap_or_default().to_string().as_str() {
            "file" => wav = Some(field.bytes().await.map_err(|e| bad(e.to_string()))?),
            "model" => asked = field.text().await.map_err(|e| bad(e.to_string()))?,
            name @ ("language" | "prompt" | "temperature") => {
                let v = field.text().await.map_err(|e| bad(e.to_string()))?;
                extra.push((name.to_string(), v));
            }
            _ => {}
        }
    }
    let wav = wav.ok_or_else(|| bad("the form has no file"))?;
    let (pcm, rate) = agent_voice::voice::audio::read_wav(&wav).map_err(bad)?;
    let pcm = agent_voice::voice::audio::to_whisper_rate(&pcm, rate);
    let started = std::time::Instant::now();
    let seconds = pcm.len() as f32 / agent_voice::voice::audio::SPEECH_RATE as f32;
    let id = api.engines.pick(&asked);
    let (h, _) = crate::audio::read(&api.engines, &id, &pcm, &extra).await.map_err(|(s, e)| Failure(s, e))?;
    tracing::info!("read {seconds:.1}s of speech with {id} through the engine in {:.1}s", started.elapsed().as_secs_f32());
    Ok(Json(json!({ "text": h.text, "no_speech_prob": h.no_speech, "avg_logprob": h.avg_logprob })))
}

#[derive(Deserialize)]
pub(super) struct SpeechRequest {
    input: String,
    #[serde(default)]
    voice: String,
    /// `pcm` streams raw 16 bit little endian mono samples as each sentence is made; anything
    /// else is one WAV when all of it is made.
    #[serde(default)]
    response_format: String,
    #[serde(default)]
    seed: Option<u64>,
}

pub const INPUT_MAX: usize = 20_000;

/// OpenAI's text to speech, answered with Phonon by the engine child. Takes `{"input": "...",
/// "voice": "Hadley"}` and answers a 16 bit mono WAV. With `"response_format": "pcm"` it
/// answers raw samples instead, a frame at a time as they are made, with the rate in the
/// `x-sample-rate` header, so the first words can be played while the rest are still coming.
pub(super) async fn speak(
    State(api): State<Api>,
    Json(req): Json<SpeechRequest>,
) -> Result<Response, Failure> {
    let text = req.input.trim();
    if text.is_empty() {
        return Err(bad("there is nothing to say"));
    }
    if text.len() > INPUT_MAX {
        return Err(bad(format!("too long to say in one go: {INPUT_MAX} characters at most")));
    }
    let started = std::time::Instant::now();
    let stream = req.response_format.eq_ignore_ascii_case("pcm");
    let res = crate::audio::speak(&api.engines, text, &req.voice, stream, req.seed).await.map_err(|(s, e)| Failure(s, e))?;
    tracing::info!("speech through the engine, first bytes in {:.1}s", started.elapsed().as_secs_f32());
    Ok(res)
}

/// Where the speech models run: the device a model loaded now would use, and what each is using
/// once it has been used.
pub(super) async fn audio_status(State(api): State<Api>) -> Json<agentbench_core::AudioStatus> {
    Json(crate::audio::status(&api.engines).await)
}

/// The speech to text models this server reads with, in OpenAI's `/v1/models` shape plus what a
/// picker needs: `{"data": [{"id", "label", "size_mb", "installed", "default"}]}`.
pub(super) async fn speech_models(State(api): State<Api>) -> Json<serde_json::Value> {
    let (have, default) = (api.engines.whisper_installed(), api.engines.default_model());
    let data: Vec<_> = agent_voice::voice::LOCAL_MODELS
        .iter()
        .map(|m| json!({ "id": m.0, "object": "model", "label": m.2, "size_mb": m.3, "installed": have.iter().any(|h| h == m.0), "default": m.0 == default }))
        .collect();
    Json(json!({ "object": "list", "data": data }))
}

/// The voices this server can speak in: `{"voices": [{"id", "label", "installed"}]}`.
pub(super) async fn voices(State(api): State<Api>) -> Json<serde_json::Value> {
    Json(crate::audio::voices(&api.engines).await)
}

pub(super) fn routes() -> Router<Api> {
    Router::new()
        .route("/v1/audio/transcriptions", post(transcribe))
        .route("/v1/audio/speech", post(speak))
        .route("/v1/audio/voices", get(voices))
        .route("/v1/audio/models", get(speech_models))
        .route("/v1/audio/status", get(audio_status))
}
