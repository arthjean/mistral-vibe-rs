#!/usr/bin/env python3
"""Capture what the pinned Python reference resolves an audio session from.

Voice input and read-aloud both start from a configuration document. The
reference walks it in three steps, and every one of them is observable without
a microphone, a speaker or a socket: the schema resolves an active alias into a
model entry and that entry's provider, the app-server projects the pair into
the two views a client renders, and the per-direction client reads five values
off those views before it ever connects. This script drives all three over
documents it authors itself.

Four resolution families come out of this script, and eight behavior families
out of `voice_behavior.py`, which drives the same reference past resolution
with every device, socket and endpoint scripted. All twelve are what the
Rust replays compare (schema 4 dropped the ``audioMetadata`` behavior family,
whose builder left the Python package at v3; `voice_behavior.py` says where it
went):

``constants``                the audio defaults, the per-entry field defaults
                             and the closed vocabularies
``transcriptionResolution``  the model, the provider and the failure cause per
                             document, for voice input
``speechResolution``         the same, for read-aloud
``wireFrames``               the request each direction would put on the wire,
                             intercepted one call before the connection

The wire frames are taken at the last seam before the network. The realtime
transcription URL is the one the vendored SDK hands its websocket opener, and
the speech request is the one it hands its HTTP sender; both are intercepted
and neither is sent, which is why the socket guard below stays silent for a
successful run. Reading the URL rather than reconstructing it is what makes the
corpus an oracle for the endpoint this port builds itself.

From v3 on, each client resolves its credential per request before it reaches
that seam (``resolve_snapshot`` in ``vibe/core/platform_auth/_mistral.py``,
called from ``vibe/cli/transcribe/mistral_transcribe_client.py`` and
``vibe/cli/tts/mistral_tts_client.py``). A provider whose credential resolves
to nothing is refused there: the realtime stream ends on an error event and the
speech call raises, and neither reaches the wire. Such a frame, new in schema
4, records a ``refusal`` naming the class of that event or exception in place
of the endpoint, the headers and the body, and its credential records the
reason the provider gave.

Two artifacts come out of a run::

    .parity/voice-corpus.json                the full capture, gitignored
    crates/vibe-voice/tests/voice/corpus.json  the committed corpus

No credential is recorded. Every environment variable a document names is set
to a sentinel before the capture, so a resolved credential is recorded as the
variable it came from and never as a value, and ``VIBE_TEST_DISABLE_KEYRING``
keeps the secret store out of the run entirely. Every other name in the corpus
is supplied by the documents in ``voice_cases.py``, which are authored for this
capture; the reference contributes verdicts, defaults and exception class names,
never prose.

Usage::

    scripts/parity/voice.py --reference /path/to/reference --corpus

``VIBE_REFERENCE`` sets the checkout for machines that do not hold it at the
default path; ``--reference`` wins over it. The wrapper re-executes itself with
the reference interpreter, reading the pinned commit through ``git archive`` so
the checkout is never moved.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
from pathlib import Path
import platform
import socket
import sys
import tomllib
from typing import Any

from pin import DEFAULT_REFERENCE
from reference import DEFAULT_CACHE, OracleError, reexecute_pinned
from reference import add_commit_argument
from inprocess import SocketGuard
from voice_cases import CREDENTIAL_VARIABLES, DOCUMENTS

SCHEMA_VERSION = 4
DEFAULT_OUTPUT = Path(".parity/voice-corpus.json")
DEFAULT_CORPUS = Path("crates/vibe-voice/tests/voice/corpus.json")
CREDENTIAL_SENTINEL = "parity-sentinel-credential"

KEYRING_DISABLE_VARIABLE = "VIBE_TEST_DISABLE_KEYRING"

SPEECH_INPUT = "fixture summary"


class _Guard(SocketGuard):
    def install(self) -> None:
        super().install()
        self._guard_audio()

    def _guard_audio(self) -> None:
        try:
            import miniaudio
        except Exception:
            return
        for name in ("Devices", "PlaybackDevice", "CaptureDevice"):
            if hasattr(miniaudio, name):
                setattr(miniaudio, name, self.refuse(f"miniaudio.{name}"))

    def verify(self) -> None:
        self._refused("the network guard is not armed", socket.getaddrinfo, "fixture.invalid", 443)
        try:
            import miniaudio
        except Exception:
            self.attempts.clear()
            return
        self._refused("the audio device guard is not armed", miniaudio.Devices)
        self.attempts.clear()

    @staticmethod
    def _refused(complaint: str, call: Any, *arguments: Any) -> None:
        try:
            call(*arguments)
        except OracleError:
            return
        except Exception as error:
            raise OracleError(f"{complaint}: {type(error).__name__}") from error
        raise OracleError(complaint)


GUARD = _Guard()


class _Intercepted(Exception):
    def __init__(self, payload: dict[str, Any]) -> None:
        super().__init__("intercepted")
        self.payload = payload


def _initialize_harness() -> None:
    from vibe.core.config.harness_files import init_harness_files_manager

    init_harness_files_manager()


async def _build_config(document: str) -> Any:
    from vibe.core.config.builder import ConfigBuilder
    from vibe.core.config.layers.default import DefaultConfigLayer
    from vibe.core.config.layers.overrides import OverridesLayer
    from vibe.core.config.vibe_schema import VibeConfigSchema

    builder = ConfigBuilder(VibeConfigSchema)
    builder.add_layer(DefaultConfigLayer(schema=VibeConfigSchema))
    builder.add_layer(OverridesLayer(data=tomllib.loads(document), name="user"))
    return await builder.build()


def _config_view_outcome(config: Any) -> str:
    from vibe.app_server._projection import project_config_view

    try:
        project_config_view(config)
    except Exception as error:
        return type(error).__name__
    return "resolved"


def _transcription_resolution(config: Any) -> dict[str, Any]:
    from vibe.app_server._projection import (
        _project_transcribe_model,
        _project_transcribe_provider,
    )

    try:
        model = config.get_active_transcribe_model()
    except Exception as error:
        return {"outcome": "error", "error": {"stage": "model", "type": type(error).__name__}}
    try:
        provider = config.get_transcribe_provider_for_model(model)
    except Exception as error:
        return {
            "outcome": "error",
            "error": {"stage": "provider", "type": type(error).__name__},
        }
    view = _project_transcribe_model(model)
    provider_view = _project_transcribe_provider(provider)
    return {
        "outcome": "resolved",
        "model": {
            "name": view.name,
            "sampleRate": view.sample_rate,
            "encoding": view.encoding,
            "language": view.language,
            "targetStreamingDelayMs": view.target_streaming_delay_ms,
        },
        "provider": {
            "apiBase": provider_view.api_base,
            "apiKeyEnvVar": provider_view.api_key_env_var,
            "client": provider_view.client,
        },
    }


def _speech_resolution(config: Any) -> dict[str, Any]:
    from vibe.app_server._projection import _project_tts_model, _project_tts_provider

    try:
        model = config.get_active_tts_model()
    except Exception as error:
        return {"outcome": "error", "error": {"stage": "model", "type": type(error).__name__}}
    try:
        provider = config.get_tts_provider_for_model(model)
    except Exception as error:
        return {
            "outcome": "error",
            "error": {"stage": "provider", "type": type(error).__name__},
        }
    view = _project_tts_model(model)
    provider_view = _project_tts_provider(provider)
    return {
        "outcome": "resolved",
        "model": {
            "name": view.name,
            "voice": view.voice,
            "responseFormat": view.response_format,
        },
        "provider": {
            "apiBase": provider_view.api_base,
            "apiKeyEnvVar": provider_view.api_key_env_var,
            "client": provider_view.client,
        },
    }


async def _credential(client: Any, env_var: str) -> dict[str, Any]:
    from vibe.core.platform_auth import PlatformCredentialRequired
    from vibe.core.platform_auth._mistral import resolve_snapshot

    snapshot = await resolve_snapshot(
        getattr(client, "_credentials"), getattr(client, "_server_url")
    )
    if isinstance(snapshot, PlatformCredentialRequired):
        return {"envVar": env_var, "source": "unset", "reason": snapshot.reason}
    if snapshot.headers.get("Authorization") == f"Bearer {CREDENTIAL_SENTINEL}":
        return {"envVar": env_var, "source": "environment"}
    raise OracleError(
        f"the credential for {env_var!r} came from neither the environment nor an "
        "unset variable, so the capture cannot record its origin without reading it"
    )


async def _transcription_frame(config: Any) -> dict[str, Any]:
    from vibe.app_server._projection import (
        _project_transcribe_model,
        _project_transcribe_provider,
    )
    from vibe.cli.transcribe.factory import make_transcribe_client
    from mistralai.extra.realtime import transcription as realtime_transcription

    model = config.get_active_transcribe_model()
    provider = config.get_transcribe_provider_for_model(model)
    model_view = _project_transcribe_model(model)
    provider_view = _project_transcribe_provider(provider)
    client = make_transcribe_client(provider_view, model_view)

    original = realtime_transcription.connect
    captured: dict[str, Any] = {}

    def intercept(url: str, *arguments: Any, **keywords: Any) -> Any:
        headers = keywords.get("additional_headers") or {}
        captured.update({"url": url, "headerNames": sorted(headers)})
        raise _Intercepted(captured)

    async def empty() -> Any:
        return
        yield b""

    from vibe.cli.transcribe.transcribe_client_port import TranscribeError

    realtime_transcription.connect = intercept  # type: ignore[assignment]
    refusal: dict[str, Any] | None = None
    try:
        credential = await _credential(client, provider_view.api_key_env_var)
        async for event in client.transcribe(empty()):
            if not captured and isinstance(event, TranscribeError):
                refusal = {"type": type(event).__name__}
            break
    except OracleError:
        raise
    except Exception:
        pass
    finally:
        realtime_transcription.connect = original  # type: ignore[assignment]
        await client.close()
    if not captured and refusal is None:
        raise OracleError("the transcription stream never reached its opener")

    audio_format = getattr(client, "_audio_format")
    frame: dict[str, Any] = {
        "serverUrl": getattr(client, "_server_url"),
        "model": getattr(client, "_model_name"),
        "audioFormat": {
            "encoding": audio_format.encoding,
            "sampleRate": audio_format.sample_rate,
        },
        "targetStreamingDelayMs": getattr(client, "_target_streaming_delay_ms"),
        "credential": credential,
    }
    if refusal is not None:
        return {**frame, "refusal": refusal}
    return {
        **frame,
        "endpointUrl": captured["url"],
        "headerNames": captured["headerNames"],
    }


async def _speech_frame(config: Any) -> dict[str, Any]:
    from vibe.app_server._projection import _project_tts_model, _project_tts_provider
    from vibe.cli.tts.factory import make_tts_client
    from mistralai.client.basesdk import BaseSDK

    model = config.get_active_tts_model()
    provider = config.get_tts_provider_for_model(model)
    model_view = _project_tts_model(model)
    provider_view = _project_tts_provider(provider)
    client = make_tts_client(provider_view, model_view)

    original = BaseSDK.do_request_async
    captured: dict[str, Any] = {}

    async def intercept(self: Any, *arguments: Any, **keywords: Any) -> Any:
        request = keywords.get("request") or arguments[1]
        body = request.content or b""
        captured.update({
            "method": request.method,
            "url": str(request.url),
            "body": json.loads(body) if body else {},
            "headerNames": sorted(name.lower() for name in request.headers),
        })
        raise _Intercepted(captured)

    from vibe.core.platform_auth import PlatformCredentialUnavailable

    BaseSDK.do_request_async = intercept  # type: ignore[assignment]
    refusal: dict[str, Any] | None = None
    try:
        credential = await _credential(client, provider_view.api_key_env_var)
        await client.speak(SPEECH_INPUT)
    except OracleError:
        raise
    except PlatformCredentialUnavailable as error:
        if not captured:
            refusal = {"type": type(error).__name__}
    except Exception:
        pass
    finally:
        BaseSDK.do_request_async = original  # type: ignore[assignment]
        await client.close()
    if not captured and refusal is None:
        raise OracleError("the speech call never reached its sender")

    frame: dict[str, Any] = {
        "serverUrl": getattr(client, "_server_url"),
        "model": getattr(client, "_model_name"),
        "voice": getattr(client, "_voice"),
        "responseFormat": getattr(client, "_response_format"),
        "credential": credential,
    }
    if refusal is not None:
        return {**frame, "refusal": refusal}
    return {
        **frame,
        "method": captured["method"],
        "endpointUrl": captured["url"],
        "body": captured["body"],
    }


def capture_constants() -> dict[str, Any]:
    from vibe.cli.audio_player.audio_player import (
        DEFAULT_BUFFER_MS,
        DEFAULT_SAMPLE_WIDTH,
    )
    from vibe.cli.voice_manager.voice_manager import TRANSCRIPTION_DRAIN_TIMEOUT
    from vibe.core.config.models import (
        TranscribeModelConfig,
        TranscribeProviderConfig,
        TTSModelConfig,
        TTSProviderConfig,
    )
    from vibe.core.config.vibe_schema import (
        DEFAULT_ACTIVE_TRANSCRIBE_MODEL_CONFIG,
        DEFAULT_ACTIVE_TTS_MODEL_CONFIG,
        DEFAULT_TRANSCRIBE_PROVIDERS,
        DEFAULT_TTS_PROVIDERS,
    )
    from vibe.utils.audio import RecordingMode

    def field_defaults(model: Any, names: tuple[str, ...]) -> dict[str, Any]:
        return {
            name: model.model_fields[name].default
            for name in names
            if name in model.model_fields
        }

    transcribe_provider = DEFAULT_TRANSCRIBE_PROVIDERS[0]
    tts_provider = DEFAULT_TTS_PROVIDERS[0]
    return {
        "transcribe": {
            "activeAlias": DEFAULT_ACTIVE_TRANSCRIBE_MODEL_CONFIG.alias,
            "modelName": DEFAULT_ACTIVE_TRANSCRIBE_MODEL_CONFIG.name,
            "providerName": transcribe_provider.name,
            "apiBase": transcribe_provider.api_base,
            "apiKeyEnvVar": transcribe_provider.api_key_env_var,
            "modelFieldDefaults": field_defaults(
                TranscribeModelConfig,
                ("sample_rate", "encoding", "language", "target_streaming_delay_ms"),
            ),
            "providerFieldDefaults": field_defaults(
                TranscribeProviderConfig, ("api_base", "api_key_env_var", "client")
            ),
        },
        "speech": {
            "activeAlias": DEFAULT_ACTIVE_TTS_MODEL_CONFIG.alias,
            "modelName": DEFAULT_ACTIVE_TTS_MODEL_CONFIG.name,
            "providerName": tts_provider.name,
            "apiBase": tts_provider.api_base,
            "apiKeyEnvVar": tts_provider.api_key_env_var,
            "modelFieldDefaults": field_defaults(
                TTSModelConfig, ("voice", "response_format")
            ),
            "providerFieldDefaults": field_defaults(
                TTSProviderConfig, ("api_base", "api_key_env_var", "client")
            ),
        },
        "vocabularies": {
            "audioClient": _literals("AudioClient"),
            "transcriptionEncoding": _literals("TranscriptionEncoding"),
            "speechOutputFormat": _literals("SpeechOutputFormat"),
            "recordingMode": [mode.value for mode in RecordingMode],
        },
        "transcriptionDrainTimeoutSeconds": TRANSCRIPTION_DRAIN_TIMEOUT,
        "playback": {
            "bufferMs": DEFAULT_BUFFER_MS,
            "sampleWidth": DEFAULT_SAMPLE_WIDTH,
        },
    }


def _literals(name: str) -> list[str]:
    import typing

    import vibe.config_values as values

    alias = getattr(values, name)
    arguments = typing.get_args(alias.__value__)
    return [str(argument) for argument in arguments]


async def capture_documents() -> tuple[
    list[dict[str, Any]], list[dict[str, Any]], list[dict[str, Any]]
]:
    _initialize_harness()
    transcription: list[dict[str, Any]] = []
    speech: list[dict[str, Any]] = []
    frames: list[dict[str, Any]] = []
    for document in DOCUMENTS:
        case = document["id"]
        try:
            config = await _build_config(document["toml"])
        except Exception as error:
            failure = {
                "case": case,
                "outcome": "error",
                "error": {"stage": "build", "type": type(error).__name__},
                "validationWarnings": 0,
                "configView": "unbuilt",
            }
            transcription.append(dict(failure))
            speech.append(dict(failure))
            continue
        warnings = len(config.validation_warnings)
        view = _config_view_outcome(config)
        transcribed = {
            "case": case,
            **_transcription_resolution(config),
            "validationWarnings": warnings,
            "configView": view,
        }
        spoken = {
            "case": case,
            **_speech_resolution(config),
            "validationWarnings": warnings,
            "configView": view,
        }
        transcription.append(transcribed)
        speech.append(spoken)
        frame: dict[str, Any] = {"case": case}
        if transcribed["outcome"] == "resolved":
            frame["transcription"] = await _transcription_frame(config)
        if spoken["outcome"] == "resolved":
            frame["speech"] = await _speech_frame(config)
        frames.append(frame)
    return transcription, speech, frames


def parse_arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reference", type=Path, default=DEFAULT_REFERENCE)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument("--python", type=Path, default=None)
    parser.add_argument(
        "--corpus",
        type=Path,
        nargs="?",
        const=DEFAULT_CORPUS,
        default=None,
        help=(
            "also write the committed corpus, which the Rust replay reads "
            f"unconditionally (default {DEFAULT_CORPUS})"
        ),
    )
    parser.add_argument("--cache", type=Path, default=DEFAULT_CACHE)
    add_commit_argument(parser)
    return parser.parse_args()


def build_corpus(reference: dict[str, str], families: dict[str, Any]) -> dict[str, Any]:
    return {
        "schemaVersion": SCHEMA_VERSION,
        "reference": {"commit": reference["commit"]},
        "note": (
            "Voice corpus: what the pinned reference resolves an audio session from, per "
            "configuration document. Every document, alias, model name, provider name, host "
            "and variable is authored by scripts/parity/voice.py; the reference contributes "
            "resolved values, defaults and exception class names, and no reference-authored "
            "text, no reference source and no machine path is recorded. A failure is recorded "
            "as a stage and an exception class rather than a message, so the replay compares "
            "causes. The two wire frames are intercepted at the last call before the network, "
            "the websocket opener and the HTTP sender, so nothing is ever sent. No credential "
            "is recorded: every variable a document names carries a sentinel during the "
            "capture and is recorded as a variable name and an origin. The behavior families "
            "drive the reference's recorder, player, realtime client, dictation and read-aloud "
            "managers, turn summary service and editor bridge over stand-ins "
            "scripts/parity/voice_behavior.py authors; a text the reference writes is recorded "
            "as its length and SHA-256 only. Regenerate with "
            "scripts/parity/voice.py --corpus when the pinned reference moves."
        ),
        "documents": DOCUMENTS,
        **families,
    }


def main() -> int:
    arguments = parse_arguments()
    try:
        commit, _ = reexecute_pinned(
            arguments.reference,
            arguments.expected_commit,
            cache=arguments.cache,
            override=arguments.python,
        )
        reference = {"commit": commit, "path": str(arguments.reference)}
        os.environ[KEYRING_DISABLE_VARIABLE] = "1"
        for variable in CREDENTIAL_VARIABLES:
            os.environ[variable] = CREDENTIAL_SENTINEL
        GUARD.install()
        GUARD.verify()
        constants = capture_constants()
        transcription, speech, frames = asyncio.run(capture_documents())
        import voice_behavior

        behavior = asyncio.run(
            voice_behavior.capture_behavior(CREDENTIAL_SENTINEL, _build_config)
        )
    except OracleError as error:
        print(f"voice capture failed: {error}", file=sys.stderr)
        return 1

    if GUARD.attempts:
        print(f"voice capture failed: guarded calls {GUARD.attempts}", file=sys.stderr)
        return 1

    shortfalls = []
    if len(DOCUMENTS) < 20:
        shortfalls.append(f"documents holds {len(DOCUMENTS)} entries, under 20")
    if not any(record["outcome"] == "error" for record in transcription + speech):
        shortfalls.append("no document records a reference failure")
    if not any("transcription" in frame and "speech" in frame for frame in frames):
        shortfalls.append("no document records both wire frames")
    if shortfalls:
        print("voice capture failed: " + "; ".join(shortfalls), file=sys.stderr)
        return 1

    families = {
        "constants": constants,
        "transcriptionResolution": transcription,
        "speechResolution": speech,
        "wireFrames": frames,
        **behavior,
    }
    corpus = build_corpus(reference, families)

    serialized = json.dumps(corpus)
    if CREDENTIAL_SENTINEL in serialized:
        print(
            "voice capture failed: a resolved credential reached the corpus",
            file=sys.stderr,
        )
        return 1

    full = {
        **corpus,
        "reference": reference,
        "platform": platform.system().lower(),
        "python": platform.python_version(),
    }
    _write(arguments.output, full)
    if arguments.corpus is not None:
        _write(arguments.corpus, corpus)

    counted = {
        "transcriptionResolution": len(transcription),
        "speechResolution": len(speech),
        "wireFrames": sum(
            len([key for key in frame if key != "case"]) for frame in frames
        ),
        **{family: len(records) for family, records in behavior.items()},
    }
    total = sum(counted.values())
    print(
        f"captured {total} scenarios across {len(counted)} families plus the constants block "
        f"from {reference['commit'][:12]} into {arguments.output}"
    )
    for family, count in counted.items():
        print(f"  {family}: {count}")
    if arguments.corpus is not None:
        print(f"wrote the committed corpus to {arguments.corpus}")
    return 0


def _write(path: Path, document: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    staged = path.with_name(f"{path.name}.{os.getpid()}.tmp")
    staged.write_text(
        json.dumps(document, indent=2, sort_keys=True, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="",
    )
    os.replace(staged, path)


if __name__ == "__main__":
    sys.exit(main())
