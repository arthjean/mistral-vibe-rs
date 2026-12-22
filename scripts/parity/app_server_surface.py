#!/usr/bin/env python3
"""Capture the app-server wire surface the pinned Python reference declares.

The reference checkout is a read-only behavioral oracle. This script imports
its ``protocol`` and ``_connection_protocol`` modules and records what crosses
the wire: the method inventory, the client-tool and notification vocabularies,
the protocol error codes, the enum value sets, the discriminated unions and a
per-model field census carrying each field's camelCase alias, required flag and
declared type kind.

Everything captured is a name, an alias, an enum value, a discriminator value or
a boolean. No description, docstring or other reference-authored prose is read
or written, which is what lets the corpus be committed under ``NOTICE``, exactly
as ``scripts/parity/config_surface.py`` already does for configuration.

Usage::

    scripts/parity/app_server_surface.py --reference /path/to/reference
    scripts/parity/app_server_surface.py --interpreter /path/to/python

``VIBE_REFERENCE`` sets the checkout for machines that do not hold it at the
default path; ``--reference`` wins over it. The checkout must sit exactly on the
pinned commit: a corpus captured from any other revision is not an oracle for
the replay that reads it, so the script refuses to write one.

The wrapper re-executes itself with the reference interpreter, importing the
pinned commit extracted with ``git archive`` (``scripts/parity/reference.py``).
"""

from __future__ import annotations

import argparse
import enum
import json
from pathlib import Path
import sys
import types
import typing
from typing import Annotated, Any, Literal, Union, get_args, get_origin

from pin import DEFAULT_REFERENCE
from reference import OracleError, add_commit_argument, reexecute_pinned

SCHEMA_VERSION = 2
DEFAULT_OUTPUT = Path("crates/vibe-app-server/tests/app-server-surface/corpus.json")
MAX_CAPTURED_STRING = 200

NOTE = (
    "Captured by scripts/parity/app_server_surface.py from the pinned reference. "
    "Names, aliases, required flags, type kinds, enum values and discriminator "
    "values only: no reference-authored prose."
)


METHOD_MODELS: dict[str, tuple[str | None, str | None]] = {
    "account/read": ("AccountReadParams", "AccountReadResponse"),
    "agents/install": ("AgentInstallParams", "AgentsListResponse"),
    "agents/list": ("AgentsListParams", "AgentsListResponse"),
    "agents/uninstall": ("AgentInstallParams", "AgentsListResponse"),
    "artifacts/list": ("ArtifactsListParams", "ArtifactsListResponse"),
    "artifacts/markViewed": ("ArtifactsMarkViewedParams", "EmptyResponse"),
    "artifacts/subscribe": (None, "EmptyResponse"),
    "artifacts/sync": ("ArtifactsSyncParams", "EmptyResponse"),
    "callback/result": ("CallbackResultParams", "CallbackResultResponse"),
    "config/effective/read": ("ConfigEffectiveReadParams", "ConfigEffectiveReadResponse"),
    "config/fields/read": ("ConfigFieldsReadParams", "ConfigFieldsReadResponse"),
    "config/model/write": ("ModelConfigWriteParams", "ConfigWriteResponse"),
    "config/proxy/read": ("ConfigProxyReadParams", "ConfigProxyReadResponse"),
    "config/proxy/write": ("ConfigProxyWriteParams", "EmptyResponse"),
    "config/read": ("ConfigReadParams", "ConfigReadResponse"),
    "config/reload": ("ConfigReloadParams", "ConfigMutationResponse"),
    "config/schema": ("ConfigSchemaReadParams", "ConfigSchemaReadResponse"),
    "config/write": ("ConfigWriteParams", "ConfigWriteResponse"),
    "connector_catalog/auth/request": (
        "ConnectorCatalogAuthRequestParams",
        "ConnectorCatalogAuthRequestResponse",
    ),
    "connector_catalog/connect": (
        "ConnectorCatalogConnectParams",
        "ConnectorCatalogMutationResponse",
    ),
    "connector_catalog/read": (
        "ConnectorCatalogReadParams",
        "ConnectorCatalogReadResponse",
    ),
    "connector_catalog/refresh": (
        "ConnectorCatalogRefreshParams",
        "ConnectorCatalogMutationResponse",
    ),
    "connector_catalog/toggle": (
        "ConnectorCatalogToggleParams",
        "ConnectorCatalogMutationResponse",
    ),
    "connectors/auth/read": ("ConnectorAuthReadParams", "ConnectorAuthReadResponse"),
    "connectors/read": ("ConnectorsReadParams", "ConnectorsReadResponse"),
    "connectors/refresh": ("ConnectorRefreshParams", "ConnectorRefreshResponse"),
    "diagnostics/logs/read": (
        "DiagnosticsLogsReadParams",
        "DiagnosticsLogsReadResponse",
    ),
    "events/read": ("EventsReadParams", "EventBatch"),
    "feedback/record": ("FeedbackRecordParams", "EmptyResponse"),
    "feedback/shouldShow": ("FeedbackShouldShowParams", "FeedbackShouldShowResponse"),
    "identity/read": ("IdentityReadParams", "IdentityReadResponse"),
    "imports/discover": ("ImportDiscoveryParams", "ImportDiscoveryResponse"),
    "imports/read": ("ImportJobReadParams", "ImportJobReadResponse"),
    "imports/start": ("ImportJobStartParams", "ImportJobStartResponse"),
    "loops/clear": ("LoopsClearParams", "LoopsClearResponse"),
    "loops/create": ("LoopsCreateParams", "LoopsCreateResponse"),
    "loops/delete": ("LoopsDeleteParams", "LoopsDeleteResponse"),
    "loops/list": ("LoopsListParams", "LoopsListResponse"),
    "mcp/add": ("MCPAddParams", "MCPAddResponse"),
    "mcp/login": ("MCPLoginParams", "MCPCatalogMutationResponse"),
    "mcp/logout": ("MCPLogoutParams", "MCPCatalogMutationResponse"),
    "mcp/read": ("MCPReadParams", "MCPReadResponse"),
    "mcp/refresh": ("MCPRefreshParams", "MCPCatalogMutationResponse"),
    "mcp/toggle": ("MCPToggleParams", "MCPCatalogMutationResponse"),
    "mcp_catalog/add": ("MCPAddParams", "MCPAddResponse"),
    "mcp_catalog/login": ("MCPLoginParams", "MCPCatalogMutationResponse"),
    "mcp_catalog/logout": ("MCPLogoutParams", "MCPCatalogMutationResponse"),
    "mcp_catalog/read": ("MCPReadParams", "MCPReadResponse"),
    "mcp_catalog/refresh": ("MCPRefreshParams", "MCPCatalogMutationResponse"),
    "mcp_catalog/remove": ("MCPRemoveParams", "MCPRemoveResponse"),
    "mcp_catalog/toggle": ("MCPToggleParams", "MCPCatalogMutationResponse"),
    "narration/summarize": ("NarrationSummarizeParams", "NarrationSummarizeResponse"),
    "platformCredentials/headers": (
        "PlatformCredentialHeadersParams",
        "PlatformCredentialHeadersResponse",
    ),
    "plugin/info": ("PluginInfoParams", "PluginInfoResponse"),
    "plugin/reload": ("PluginReloadParams", "PluginReloadResponse"),
    "plugin_catalog/read": ("PluginCatalogReadParams", "PluginCatalogReadResponse"),
    "plugins/read": ("PluginCatalogReadParams", "PluginCatalogReadResponse"),
    "projectLinks/create": ("ProjectLinksCreateParams", "ProjectLinkMutationResponse"),
    "projectLinks/inspectRoot": (
        "ProjectLinksInspectRootParams",
        "ProjectLinksInspectRootResponse",
    ),
    "projectLinks/link": ("ProjectLinksLinkParams", "ProjectLinkMutationResponse"),
    "projectLinks/list": ("ProjectLinksListParams", "ProjectLinksListResponse"),
    "projectLinks/picker/load": (
        "ProjectLinksPickerLoadParams",
        "ProjectLinksPickerLoadResponse",
    ),
    "projectLinks/picker/loadMore": (
        "ProjectLinksPickerLoadMoreParams",
        "ProjectLinksPickerLoadMoreResponse",
    ),
    "projectLinks/resolveRoot": (
        "ProjectLinksResolveRootParams",
        "ProjectLinksResolveRootResponse",
    ),
    "projectLinks/save": ("ProjectLinksSaveParams", "ProjectLinkMutationResponse"),
    "projectLinks/unlink": ("ProjectLinksUnlinkParams", "ProjectLinksUnlinkResponse"),
    "projects/create": ("ProjectsCreateParams", "ProjectMutationResponse"),
    "projects/list": ("ProjectsListParams", "ProjectsListResponse"),
    "projects/remove": ("ProjectsRemoveParams", "EmptyResponse"),
    "projects/rename": ("ProjectsRenameParams", "ProjectMutationResponse"),
    "providerAuth/read": ("ProviderAuthReadParams", "ProviderAuthReadResponse"),
    "review/approve": ("ReviewMutationParams", "EmptyResponse"),
    "review/baseline": ("ReviewBaselineParams", "ReviewBaselineResponse"),
    "review/hunks": ("ReviewHunksParams", "ReviewHunksResponse"),
    "review/revert": ("ReviewMutationParams", "EmptyResponse"),
    "review/state": ("ReviewStateParams", "ReviewStateResponse"),
    "review/turnDiff": ("ReviewTurnDiffParams", "ReviewTurnDiffResponse"),
    "runtime/read": ("RuntimeReadParams", "RuntimeReadResponse"),
    "session/agent/update": ("AgentSwitchParams", "RuntimeMutationResponse"),
    "session/archive": ("SessionArchiveParams", "SessionArchiveResponse"),
    "session/backgroundProcess/output": (
        "BackgroundProcessOutputParams",
        "BackgroundProcessOutputResponse",
    ),
    "session/backgroundProcess/stop": (
        "BackgroundProcessStopParams",
        "BackgroundProcessStopResponse",
    ),
    "session/compact": ("SessionCompactParams", "SessionCompactResponse"),
    "session/context/inject": ("ContextInjectParams", "ContextInjectResponse"),
    "session/context/read": ("SessionContextReadParams", "SessionContextReadResponse"),
    "session/continue": ("SessionContinueParams", "SessionContinueResponse"),
    "session/delete": ("SessionDeleteParams", "EmptyResponse"),
    "session/fork": ("SessionForkParams", "SessionForkResponse"),
    "session/history/clear": (
        "SessionHistoryClearParams",
        "SessionHistoryClearResponse",
    ),
    "session/history/get": ("SessionHistoryGetParams", "SessionHistoryGetResponse"),
    "session/history/list": ("SessionHistoryListParams", "SessionHistoryListResponse"),
    "session/lease/subscribe": (None, "SessionLeaseSubscribeResponse"),
    "session/list": ("SessionListParams", "SessionListResponse"),
    "session/log/read": ("SessionLogReadParams", "SessionLogReadResponse"),
    "session/markAsSeen": ("SessionMarkAsSeenParams", "EmptyResponse"),
    "session/pin": ("SessionPinParams", "SessionPinResponse"),
    "session/read": ("SessionReadParams", "SessionReadResponse"),
    "session/ready/read": (None, "SessionReadyReadResponse"),
    "session/ready/wait": ("SessionReadyWaitParams", "SessionReadyWaitResponse"),
    "session/relocate": ("SessionRelocateParams", "SessionRelocateResponse"),
    "session/rename": ("SessionTitleUpdateParams", "SessionTitleUpdateResponse"),
    "session/resume": ("SessionResumeParams", "SessionResumeResponse"),
    "session/rewind": ("SessionRewindParams", "SessionRewindResponse"),
    "session/rewind/read": ("SessionRewindReadParams", "SessionRewindReadResponse"),
    "session/settings/update": ("SessionSettingsUpdateParams", "EmptyResponse"),
    "session/shellCommand": (
        "SessionShellCommandParams",
        "SessionShellCommandResponse",
    ),
    "session/start": ("SessionStartParams", "SessionStartResponse"),
    "session/stop": ("SessionStopParams", "SessionStopResponse"),
    "session/subagents/interrupt": (
        "SessionSubagentsInterruptParams",
        "SessionSubagentsInterruptResponse",
    ),
    "session/subagents/read": ("SessionSubagentsReadParams", "SessionSubagentsReadResponse"),
    "session/subagents/wait": ("SessionSubagentsWaitParams", "SessionSubagentsWaitResponse"),
    "session/title/update": ("SessionTitleUpdateParams", "SessionTitleUpdateResponse"),
    "session/turn/enqueue": ("TurnEnqueueParams", "TurnEnqueueResponse"),
    "session/turn/queue/edit/abandon": (
        "TurnQueueEditAbandonParams",
        "TurnQueueEditAbandonResponse",
    ),
    "session/turn/queue/edit/cancel": ("TurnQueueEditCancelParams", "TurnQueueEditCancelResponse"),
    "session/turn/queue/edit/save": ("TurnQueueEditSaveParams", "TurnQueueEditSaveResponse"),
    "session/turn/queue/edit/start": ("TurnQueueEditStartParams", "TurnQueueEditStartResponse"),
    "session/turn/queue/read": ("TurnQueueReadParams", "TurnQueueReadResponse"),
    "session/turn/queue/remove": ("TurnQueueRemoveParams", "TurnQueueRemoveResponse"),
    "session/turn/queue/replace": (
        "TurnQueueReplaceParams",
        "TurnQueueReplaceResponse",
    ),
    "session/turn/queue/resume": ("TurnQueueResumeParams", "TurnQueueResumeResponse"),
    "session/turn/queue/steer": ("TurnQueueSteerParams", "TurnQueueSteerResponse"),
    "session/turns/list": ("SessionTurnsListParams", "SessionTurnsListResponse"),
    "setup/oidc-cancel": ("OidcAttemptParams", "ProtocolModel"),
    "setup/oidc-clear": ("ProtocolModel", "ProtocolModel"),
    "setup/oidc-poll": ("OidcAttemptParams", "OidcPollResponse"),
    "setup/oidc-probe": ("ProtocolModel", "OidcProbeResponse"),
    "setup/oidc-start": ("ProtocolModel", "OidcStartResponse"),
    "setup/status": ("SetupStatusParams", "SetupStatusResponse"),
    "setup/store-credential": (
        "SetupStoreCredentialParams",
        "SetupStoreCredentialResponse",
    ),
    "setup/submit-choices": ("SetupSubmitChoicesParams", "SetupSubmitChoicesResponse"),
    "shell/interrupt": (None, None),
    "shell/run": ("ShellRunParams", "ShellRunResponse"),
    "skills/catalog": ("SkillsCatalogParams", "SkillsCatalogResponse"),
    "skills/convertLocal": ("SkillsConvertLocalParams", "SkillsConvertResponse"),
    "skills/detail": ("SkillsDetailParams", "SkillsDetailResponse"),
    "skills/import": ("SkillsImportParams", "RuntimeMutationResponse"),
    "skills/installed": ("SkillsInstalledParams", "SkillsInstalledResponse"),
    "skills/list": ("SkillsListParams", "SkillsListResponse"),
    "skills/local/delete": ("SkillsLocalDeleteParams", "EmptyResponse"),
    "skills/local/list": ("SkillsLocalListParams", "SkillsLocalListResponse"),
    "skills/local/read": ("SkillsLocalReadParams", "SkillsLocalReadResponse"),
    "skills/local/setEnabled": ("SkillsLocalSetEnabledParams", "SkillsLocalSetEnabledResponse"),
    "skills/local/write": ("SkillsLocalWriteParams", "SkillsLocalWriteResponse"),
    "skills/remove": ("SkillsRemoveParams", "RuntimeMutationResponse"),
    "skills/setAlias": ("SkillsSetAliasParams", "RuntimeMutationResponse"),
    "skills/setEnabled": ("SkillsSetEnabledParams", "RuntimeMutationResponse"),
    "skills/setLatest": ("SkillsSetLatestParams", "RuntimeMutationResponse"),
    "skills/setVersion": ("SkillsSetVersionParams", "RuntimeMutationResponse"),
    "skills/updates": ("SkillsUpdatesParams", "SkillsUpdatesResponse"),
    "skills/versions": ("SkillsVersionsParams", "SkillsVersionsResponse"),
    "telemetry/record": ("TelemetryRecordParams", "EmptyResponse"),
    "turn/interrupt": ("TurnInterruptParams", "TurnInterruptResponse"),
    "turn/start": ("TurnStartParams", "TurnStartResponse"),
    "turn/steer": ("TurnSteerParams", "TurnSteerResponse"),
    "vibeCode/projects/cancel": ("VibeCodeProjectCancelParams", "EmptyResponse"),
    "vibeCode/projects/create": (
        "VibeCodeProjectCreateParams",
        "VibeCodeProjectCreateResponse",
    ),
    "vibeCode/projects/loadMore": (
        "VibeCodeProjectsLoadMoreParams",
        "VibeCodeProjectsLoadMoreResponse",
    ),
    "vibeCode/projects/open": (
        "VibeCodeProjectsOpenParams",
        "VibeCodeProjectsOpenResponse",
    ),
    "vibeCode/projects/recover": (
        "VibeCodeProjectRecoverParams",
        "VibeCodeProjectRecoverResponse",
    ),
    "vibeCode/projects/select": (
        "VibeCodeProjectSelectParams",
        "VibeCodeProjectSelectResponse",
    ),
    "vibeCode/projects/unlink": (
        "VibeCodeProjectUnlinkParams",
        "VibeCodeProjectUnlinkResponse",
    ),
    "vibeCode/teleport/cancel": ("TeleportCancelParams", "TeleportCancelResponse"),
    "vibeCode/teleport/push/respond": ("TeleportPushRespondParams", "EmptyResponse"),
    "vibeCode/teleport/start": ("TeleportStartParams", "TeleportStartResponse"),
    "workspace/git/checkouts": (
        "WorkspaceGitCheckoutsParams",
        "WorkspaceGitCheckoutsResponse",
    ),
    "workspace/git/worktrees/limit/update": (
        "WorkspaceWorktreeLimitUpdateParams",
        "WorkspaceWorktreeLimitUpdateResponse",
    ),
    "workspace/git/worktrees/list": (
        "WorkspaceWorktreeListParams",
        "WorkspaceWorktreeListResponse",
    ),
    "workspace/git/worktrees/prune": (
        "WorkspaceWorktreePruneParams",
        "WorkspaceWorktreePruneResponse",
    ),
    "workspace/git/worktrees/remove": (
        "WorkspaceWorktreeRemoveConfirmParams",
        "WorkspaceWorktreeRemoveResponse",
    ),
    "workspace/prompt/prepare": (
        "WorkspacePromptPrepareParams",
        "WorkspacePromptPrepareResponse",
    ),
    "workspace/trust/decision": (
        "WorkspaceTrustDecisionParams",
        "WorkspaceTrustStatusResponse",
    ),
    "workspace/trust/status": (
        "WorkspaceTrustStatusParams",
        "WorkspaceTrustStatusResponse",
    ),
    "workspace/trust/untrustedConfig": (
        "WorkspaceUntrustedConfigParams",
        "WorkspaceUntrustedConfigResponse",
    ),
}

SERVER_REQUEST_MODELS: dict[str, tuple[str, str]] = {
    "callback/call": ("CallbackCallParams", "CallbackCallResponse"),
    "platformCredentials/resolve": (
        "PlatformCredentialsResolveParams",
        "PlatformCredentialsResolveResponse",
    ),
    "session/peer/archive": ("SessionPeerArchiveParams", "SessionPeerArchiveResponse"),
    "session/peer/list": ("SessionPeerListParams", "SessionPeerListResponse"),
    "session/peer/read": ("SessionPeerReadParams", "SessionPeerReadResponse"),
    "session/peer/restore": ("SessionPeerRestoreParams", "SessionPeerRestoreResponse"),
    "session/peer/send": ("SessionPeerSendParams", "SessionPeerSendResponse"),
    "session/spawn": ("SessionSpawnParams", "SessionSpawnResponse"),
}
CLIENT_TOOL_MODELS: dict[str, tuple[str, str]] = {
    "clientTool/readTextFile": (
        "ClientToolReadTextFileParams",
        "ClientToolReadTextFileResponse",
    ),
    "clientTool/writeTextFile": ("ClientToolWriteTextFileParams", "EmptyResponse"),
    "clientTool/terminal/create": (
        "ClientToolTerminalCreateParams",
        "ClientToolTerminalCreateResponse",
    ),
    "clientTool/terminal/wait": (
        "ClientToolTerminalParams",
        "ClientToolTerminalWaitResponse",
    ),
    "clientTool/terminal/output": (
        "ClientToolTerminalParams",
        "ClientToolTerminalOutputResponse",
    ),
    "clientTool/terminal/kill": ("ClientToolTerminalParams", "EmptyResponse"),
    "clientTool/terminal/release": ("ClientToolTerminalParams", "EmptyResponse"),
}

NOTIFICATION_MODELS: dict[str, str] = {
    "artifacts/created": "ArtifactCreatedParams",
    "artifacts/updated": "ArtifactUpdatedParams",
    "session/lease/ended": "SessionLeaseEnded",
    "imports/updated": "ImportJobUpdatedParams",
    "agentSocket/aborted": "AgentSocketAbortedParams",
    "session/snapshot": "SessionSnapshotParams",
    "session/compacted": "SessionCompactedParams",
    "session/contextCleared": "SessionContextClearedParams",
    "session/updated": "SessionUpdatedParams",
    "session/statsUpdated": "StatsUpdatedParams",
    "history/entryAdded": "HistoryEntryAddedParams",
    "history/entryUpdated": "HistoryEntryUpdatedParams",
    "turn/started": "TurnStartedParams",
    "turn/completed": "TurnCompletedParams",
    "turn/retrying": "TurnRetryingParams",
    "warning": "ServerWarningParams",
    "error": "ServerErrorParams",
    "runtime/updated": "RuntimeUpdatedParams",
    "mcp/authUrl": "MCPAuthUrlParams",
    "vibeCode/teleport/event": "TeleportEventParams",
    "turn/queueUpdated": "TurnQueueUpdatedParams",
    "session/childSessionUpdated": "ChildSessionUpdatedParams",
    "mcp_catalog/authUrl": "MCPAuthUrlParams",
    "mcp_catalog/authRequired": "MCPAuthRequiredParams",
    "connector_catalog/authRequired": "ConnectorAuthRequiredParams",
    "connector_catalog/authUrl": "ConnectorAuthUrlParams",
    "connector_catalog/authFailed": "ConnectorAuthFailedParams",
}

UNION_ROOTS: tuple[tuple[str, str], ...] = (
    ("vibe.app_server._effect_models", "EffectDetail"),
    ("vibe.app_server.models", "NoticeDetail"),
    ("vibe.app_server.models", "CallbackDetail"),
    ("vibe.app_server.models", "CallbackOutput"),
    ("vibe.app_server.models", "CallbackState"),
    ("vibe.app_server.models", "PublicHistoryEntry"),
    ("vibe.app_server.models", "ContentBlock"),
    ("vibe.app_server.models", "EffectState"),
    ("vibe.app_server.models", "TeleportEvent"),
    ("vibe.app_server.protocol", "SessionMCPServer"),
    ("vibe.app_server.protocol", "BackgroundProcessOutputResponse"),
    ("vibe.app_server._connection_protocol", "PlatformCredentialsResolveResponse"),
)
UNION_NAMES = frozenset(name for _, name in UNION_ROOTS)

EXTRA_MODEL_ROOTS: tuple[str, ...] = (
    "LocalSkillRefusalData",
    "PlatformCredentialsInvalidatedParams",
    "PublicCheckStatus",
    "PublicChecksSummary",
    "PublicPullRequestSharedEnrichment",
    "ScratchpadEffectOutput",
    "ChannelFrame",
    "EventNotificationParams",
    "EventWatermarkResponse",
    "FileEditEffectOutput",
    "FileReadEffectOutput",
    "FileSearchEffectOutput",
    "FileWriteEffectOutput",
    "InvalidParamsData",
    "InvalidParamsIssue",
    "JsonRpcErrorResponse",
    "JsonRpcSuccessResponse",
    "Notification",
    "ProtocolError",
    "PublicHistoryPage",
    "ServerRequest",
    "SessionHandoffParams",
    "SessionOpenParams",
    "SessionOptions",
    "ShellEffectOutput",
    "SkillEffectOutput",
    "SubagentEffectOutput",
    "TodoEffectOutput",
    "WebFetchEffectOutput",
    "WebSearchEffectOutput",
    "WorkspaceWorktreeRemoveParams",
)

NAMED_ENUMS: tuple[str, ...] = (
    "MCPSourceStatus",
    "PermissionScope",
    "PublicRetryCategory",
    "TurnErrorCode",
    "ToolEffectKind",
    "AccountStatus",
    "PublicTurnStopReason",
    "PublicEntryGenerationStatus",
)

SOURCE_MODULES: tuple[str, ...] = (
    "vibe.app_server.protocol",
    "vibe.app_server._connection_protocol",
    "vibe.app_server.models",
    "vibe.app_server._effect_models",
    "vibe.app_server.config",
    "vibe.app_server.review",
    "vibe.app_server.multiplex",
    "vibe.app_server._setup_oidc",
    "vibe.app_server._platform_credential_headers",
    "vibe.app_server._agent_socket",
    "vibe.utils.tool_presentation",
    "vibe.questions",
    "vibe.permissions",
)

WIRE_MODEL_BASES: tuple[tuple[str, str], ...] = (
    ("vibe.app_server._model", "ProtocolModel"),
    ("vibe.utils.tool_presentation", "PresentationModel"),
    ("vibe.questions", "QuestionModel"),
)


class Census:
    def __init__(self) -> None:
        from vibe.app_server._model import ProtocolModel

        self.protocol_model = ProtocolModel
        self.wire_models = tuple(
            getattr(__import__(module, fromlist=["_"]), name)
            for module, name in WIRE_MODEL_BASES
        )
        self.modules = [__import__(name, fromlist=["_"]) for name in SOURCE_MODULES]
        self.models: dict[str, Any] = {}
        self.enums: dict[str, Any] = {}

    def lookup(self, name: str) -> Any:
        for module in self.modules:
            found = getattr(module, name, None)
            if found is not None:
                return found
        return None

    def model(self, name: str) -> Any:
        found = self.lookup(name)
        if not isinstance(found, type) or not issubclass(found, self.wire_models):
            raise OracleError(f"reference declares no wire model named {name}")
        return found

    def describe(self, annotation: Any) -> dict[str, Any]:
        models: set[str] = set()
        enums: set[str] = set()
        literals: list[Any] = []
        optional = False
        scalars = {bool: "bool", int: "int", float: "float", str: "str"}

        def visit(node: Any) -> str | None:
            nonlocal optional
            node = self._unwrap(node)
            origin = get_origin(node)
            if node is type(None):
                optional = True
                return None
            if origin is Literal:
                for value in get_args(node):
                    if value not in literals:
                        literals.append(value)
                return "literal"
            if origin in (Union, types.UnionType):
                member_kinds = [visit(member) for member in get_args(node)]
                distinct = {kind for kind in member_kinds if kind is not None}
                if len(distinct) == 1:
                    return distinct.pop()
                return "union" if distinct else None
            if origin in (list, tuple, set, frozenset):
                for argument in get_args(node):
                    visit(argument)
                return "list"
            if origin is dict:
                arguments = get_args(node)
                if len(arguments) == 2:
                    visit(arguments[1])
                return "dict"
            if isinstance(node, type):
                if issubclass(node, self.wire_models):
                    models.add(node.__name__)
                    self.record(node)
                    return "model"
                if issubclass(node, enum.Enum):
                    enums.add(node.__name__)
                    self.enums.setdefault(node.__name__, node)
                    return "enum"
                for scalar, name in scalars.items():
                    if node is scalar:
                        return name
                return "scalar"
            return "any"

        kind = visit(annotation) or "any"
        return {
            "kind": kind,
            "optional": optional or kind == "any",
            "models": sorted(models),
            "enums": sorted(enums),
            "literals": [_wire_value(value) for value in literals],
        }

    @staticmethod
    def _unwrap(annotation: Any) -> Any:
        while get_origin(annotation) is Annotated:
            annotation = get_args(annotation)[0]
        if isinstance(annotation, typing.TypeAliasType):
            return Census._unwrap(annotation.__value__)
        return annotation

    def record(self, model: Any) -> None:
        name = model.__name__
        if name in self.models:
            return
        self.models[name] = None
        fields = []
        for field_name, info in model.model_fields.items():
            described = self.describe(info.annotation)
            fields.append({
                "name": field_name,
                "alias": info.alias or field_name,
                "required": bool(info.is_required()),
                **described,
            })
        self.models[name] = {
            "name": name,
            "fields": sorted(fields, key=lambda field: field["alias"]),
        }

    def union(self, module_name: str, name: str) -> dict[str, Any]:
        module = __import__(module_name, fromlist=["_"])
        alias = getattr(module, name, None)
        if alias is None:
            raise OracleError(f"reference declares no union named {name}")
        annotation = alias.__value__ if hasattr(alias, "__value__") else alias
        discriminator = None
        while get_origin(annotation) is Annotated:
            args = get_args(annotation)
            for meta in args[1:]:
                found = getattr(meta, "discriminator", None)
                if isinstance(found, str):
                    discriminator = found
            annotation = args[0]
        members = [arg for arg in get_args(annotation) if arg is not type(None)]
        if not members:
            raise OracleError(f"{name} resolves to no union members")
        variants = []
        for member in members:
            self.record(member)
            value = None
            if discriminator is not None:
                info = member.model_fields.get(discriminator)
                if info is not None:
                    value = _discriminator_value(info)
            variants.append({"model": member.__name__, "value": value})
        return {
            "name": name,
            "discriminator": discriminator,
            "variants": variants,
        }


def _discriminator_value(info: Any) -> Any:
    annotation = Census._unwrap(info.annotation)
    if get_origin(annotation) is Literal:
        args = get_args(annotation)
        if len(args) == 1:
            return _wire_value(args[0])
    default = info.default
    if default is not None and not isinstance(default, type(Ellipsis)):
        return _wire_value(default)
    return None


def _wire_value(value: Any) -> Any:
    if isinstance(value, enum.Enum):
        return value.value
    if isinstance(value, (str, int, float, bool)) or value is None:
        return value
    return str(value)


def capture(commit: str) -> dict[str, Any]:
    import vibe.app_server.protocol as protocol
    from vibe.app_server._connection_protocol import ClientToolMethod
    from vibe.app_server.protocol import EventNotificationParams, ProtocolErrorCode

    census = Census()

    declared = tuple(protocol.SERVER_METHODS)
    unmapped = sorted(set(declared) - set(METHOD_MODELS))
    surplus = sorted(set(METHOD_MODELS) - set(declared))
    if unmapped or surplus:
        raise OracleError(
            "the method model table no longer matches the reference inventory: "
            f"unmapped {unmapped}, surplus {surplus}"
        )

    methods = []
    for name in declared:
        params_name, response_name = METHOD_MODELS[name]
        for model_name in (params_name, response_name):
            if model_name is not None and model_name not in UNION_NAMES:
                census.record(census.model(model_name))
        methods.append({
            "name": name,
            "params": params_name,
            "response": response_name,
        })

    client_tool_names = [member.value for member in ClientToolMethod]
    if sorted(client_tool_names) != sorted(CLIENT_TOOL_MODELS):
        raise OracleError(
            "ClientToolMethod no longer matches the captured client-tool table: "
            f"{sorted(client_tool_names)}"
        )
    client_tools = []
    for name in client_tool_names:
        params_name, response_name = CLIENT_TOOL_MODELS[name]
        census.record(census.model(params_name))
        census.record(census.model(response_name))
        client_tools.append({
            "name": name,
            "params": params_name,
            "response": response_name,
        })

    server_requests = []
    for name, (params_name, response_name) in SERVER_REQUEST_MODELS.items():
        census.record(census.model(params_name))
        if response_name not in UNION_NAMES:
            census.record(census.model(response_name))
        server_requests.append({
            "name": name,
            "params": params_name,
            "response": response_name,
        })

    notifications = []
    for name, params_name in NOTIFICATION_MODELS.items():
        model = census.model(params_name)
        census.record(model)
        sequenced = issubclass(model, EventNotificationParams)
        if sequenced and not _reference_dispatches_event(name):
            raise OracleError(
                f"the reference client projection does not dispatch {name}"
            )
        notifications.append({
            "name": name,
            "params": params_name,
            "sequenced": sequenced,
        })

    for name in ("InitializeParams", "InitializeResponse", "ClientCapabilities"):
        census.record(census.model(name))
    for name in EXTRA_MODEL_ROOTS:
        census.record(census.model(name))

    unions = [census.union(module, name) for module, name in UNION_ROOTS]
    _assert_census_is_complete(census)

    enums = []
    absent_enums = []
    for name in NAMED_ENUMS:
        found = census.lookup(name)
        if found is None:
            absent_enums.append(name)
            continue
        if not isinstance(found, type) or not issubclass(found, enum.Enum):
            raise OracleError(f"{name} is not an enum in the pinned reference")
        census.enums.setdefault(name, found)
    for name, declared_enum in sorted(census.enums.items()):
        enums.append({
            "name": name,
            "values": [_wire_value(member) for member in declared_enum],
        })

    corpus = {
        "schemaVersion": SCHEMA_VERSION,
        "reference": {"commit": commit},
        "note": NOTE,
        "methods": methods,
        "clientToolMethods": client_tools,
        "serverRequests": server_requests,
        "notifications": notifications,
        "errorCodes": [_wire_value(code) for code in ProtocolErrorCode],
        "enums": enums,
        "absentEnums": absent_enums,
        "unions": unions,
        "models": [census.models[name] for name in sorted(census.models)],
    }
    _assert_no_prose(corpus)
    return corpus


def _assert_census_is_complete(census: Census) -> None:
    import importlib
    import pkgutil

    import vibe.app_server as package

    declared: dict[str, Any] = {}
    for module_info in pkgutil.iter_modules(package.__path__):
        try:
            module = importlib.import_module(f"vibe.app_server.{module_info.name}")
        except ImportError:
            continue
        for name in dir(module):
            candidate = getattr(module, name)
            if (
                isinstance(candidate, type)
                and issubclass(candidate, census.protocol_model)
                and candidate is not census.protocol_model
                and not candidate.__name__.startswith("_")
            ):
                declared[candidate.__name__] = candidate
    unreached = sorted(set(declared) - set(census.models))
    if unreached:
        raise OracleError(
            "the census walk never reached: " + ", ".join(unreached)
        )


def _reference_dispatches_event(method: str) -> bool:
    from vibe.app_server.events import UnknownNotificationError, _parse_event_params
    from vibe.app_server.protocol import Notification

    try:
        _parse_event_params(Notification(method=method, params={}))
    except UnknownNotificationError:
        return False
    except Exception:
        return True
    return True


def _assert_no_prose(node: Any, pointer: str = "") -> None:
    if isinstance(node, dict):
        for key, value in node.items():
            _assert_no_prose(value, f"{pointer}/{key}")
        return
    if isinstance(node, list):
        for index, value in enumerate(node):
            _assert_no_prose(value, f"{pointer}/{index}")
        return
    if isinstance(node, str) and len(node) > MAX_CAPTURED_STRING and pointer != "/note":
        raise OracleError(
            f"{pointer} carries a {len(node)}-character string, which NOTICE forbids"
        )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reference", type=Path, default=DEFAULT_REFERENCE)
    parser.add_argument("--interpreter", type=Path, default=None)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    add_commit_argument(parser)
    arguments = parser.parse_args()

    reference = arguments.reference.expanduser()
    try:
        commit, _ = reexecute_pinned(
            reference, arguments.expected_commit, override=arguments.interpreter
        )
        corpus = capture(commit)
    except OracleError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1

    output = arguments.output
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(corpus, indent=2, sort_keys=False) + "\n", newline="")
    print(
        f"wrote {output}: {len(corpus['methods'])} methods, "
        f"{len(corpus['clientToolMethods'])} client tools, "
        f"{len(corpus['notifications'])} notifications, "
        f"{len(corpus['models'])} models, {len(corpus['enums'])} enums, "
        f"{len(corpus['unions'])} unions"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
