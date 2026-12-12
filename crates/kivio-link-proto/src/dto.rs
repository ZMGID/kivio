use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Health & Error DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthResponse {
    pub ok: bool,
    pub version: String,
    pub relay_issuer: String,
    pub cloud_mint_public_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthProviderStatus {
    pub id: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthProvidersResponse {
    pub password_auth_enabled: bool,
    pub oauth_providers: Vec<OAuthProviderStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayStatusResponse {
    pub ok: bool,
    pub service: String,
    pub version: String,
    pub started_at: String,
    pub uptime_seconds: u64,
    pub server_time_ms: i64,
    pub relay_issuer: String,
    pub cloud_mint_public_key: String,
    pub cloud_mint_key_thumbprint: String,
    pub active_tunnels: usize,
    #[serde(default)]
    pub password_auth_enabled: bool,
    #[serde(default)]
    pub oauth_providers: Vec<OAuthProviderStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OkResponse {
    pub ok: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayApiErrorDto {
    pub code: String,
    pub error: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpop_failure_reason: Option<String>,
    #[serde(
        rename = "dpop_failure_reason",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub dpop_failure_reason_snake: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_time_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hop: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_failure: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    pub trace_id: String,
}

// ---------------------------------------------------------------------------
// Account & OAuth DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthUserDto {
    /// Alias `id` alongside `userId` so both client-runtime and CLI callers deserialize seamlessly.
    pub id: String,
    pub user_id: String,
    pub email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_provider: Option<String>,
    pub email_verified: bool,
    pub created_at: String,
}

impl AuthUserDto {
    pub fn new(
        user_id: String,
        email: String,
        display_name: Option<String>,
        email_verified: bool,
        created_at: String,
    ) -> Self {
        Self {
            id: user_id.clone(),
            user_id,
            email,
            display_name,
            avatar_url: None,
            auth_provider: None,
            email_verified,
            created_at,
        }
    }

    pub fn with_profile(
        user_id: String,
        email: String,
        display_name: Option<String>,
        avatar_url: Option<String>,
        auth_provider: Option<String>,
        email_verified: bool,
        created_at: String,
    ) -> Self {
        Self {
            id: user_id.clone(),
            user_id,
            email,
            display_name,
            avatar_url,
            auth_provider,
            email_verified,
            created_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthExchangeRequest {
    pub code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterRequest {
    pub email: String,
    pub password: String,
    #[serde(default)]
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthTokenResponse {
    pub user: AuthUserDto,
    pub access_token: String,
    pub token_type: String,
    pub expires_at: String,
}

pub type AuthSessionResponse = AuthTokenResponse;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeResponse {
    pub user: AuthUserDto,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PkceAuthorizeRequest {
    #[serde(alias = "clientId")]
    pub client_id: String,
    #[serde(alias = "codeChallenge")]
    pub code_challenge: String,
    #[serde(default = "default_s256", alias = "codeChallengeMethod")]
    pub code_challenge_method: String,
    #[serde(default, alias = "redirectUri")]
    pub redirect_uri: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
}

fn default_s256() -> String {
    "S256".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PkceAuthorizeResponse {
    pub code: String,
    pub expires_in: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DeviceAuthRequest {
    #[serde(default, alias = "clientId")]
    pub client_id: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceAuthResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: String,
    pub expires_in: i64,
    pub interval: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceApproveRequest {
    #[serde(alias = "userCode")]
    pub user_code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceApproveResponse {
    pub ok: bool,
    pub user_code: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OAuthTokenRequest {
    pub grant_type: String,
    #[serde(default)]
    pub device_code: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub code_verifier: Option<String>,
    #[serde(default)]
    pub redirect_uri: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub subject_token: Option<String>,
    #[serde(default)]
    pub subject_token_type: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthTokenResponse {
    pub access_token: String,
    pub token_type: String,
    pub expires_in: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issued_token_type: Option<String>,
}

// ---------------------------------------------------------------------------
// Environment Link, Discovery & Connect Broker DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedEndpointDto {
    pub http_base_url: String,
    pub ws_base_url: String,
    pub provider_kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentLinkChallengeRequest {
    #[serde(default = "default_true")]
    pub managed_tunnels_enabled: bool,
    #[serde(default = "default_true")]
    pub notifications_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentLinkChallengeResponse {
    pub challenge: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentLinkRequest {
    pub proof: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default = "default_true")]
    pub managed_tunnels_enabled: bool,
    #[serde(default = "default_true")]
    pub notifications_enabled: bool,
    #[serde(default)]
    pub hold_webhooks_while_offline: bool,
    #[serde(default)]
    pub device_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentLinkResponse {
    pub ok: bool,
    pub cloud_user_id: String,
    pub environment_id: String,
    pub label: String,
    pub endpoint: ManagedEndpointDto,
    pub tunnel_connect_url: String,
    pub relay_issuer: String,
    pub environment_credential: String,
    pub cloud_mint_public_key: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentListItemDto {
    pub environment_id: String,
    pub label: String,
    pub endpoint: ManagedEndpointDto,
    pub status: String,
    pub linked_at: String,
    pub checked_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descriptor: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_failure: Option<String>,
    pub generation: i64,
    pub hold_webhooks_while_offline: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListEnvironmentsResponse {
    pub environments: Vec<EnvironmentListItemDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentPreferencesRequest {
    #[serde(default)]
    pub hold_webhooks_while_offline: Option<bool>,
    #[serde(default)]
    pub notifications_enabled: Option<bool>,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentPreferencesResponse {
    pub ok: bool,
    pub hold_webhooks_while_offline: bool,
    pub notifications_enabled: bool,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentConnectRequest {
    #[serde(default, alias = "clientKeyThumbprint")]
    pub client_proof_key_thumbprint: Option<String>,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentConnectResponse {
    pub environment_id: String,
    pub endpoint: ManagedEndpointDto,
    pub credential: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudMintHttpRequest {
    pub proof: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudMintHttpResponse {
    pub credential: String,
    pub expires_at: String,
    pub proof: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudHealthHttpRequest {
    pub proof: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudHealthHttpResponse {
    pub environment_id: String,
    pub status: String,
    pub descriptor: serde_json::Value,
    pub checked_at: String,
    pub proof: String,
}

// ---------------------------------------------------------------------------
// Unattended Host Requests (`kivio link --for <email>`) DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostRequestReportedDto {
    pub host_name: String,
    pub platform: String,
    pub arch: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostRequestProofPayload {
    #[serde(default)]
    pub proof: Option<String>,
    #[serde(default)]
    pub action: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostRequestHostViewDto {
    pub request_id: String,
    pub status: String,
    pub verification_code: String,
    pub host_key_thumbprint: String,
    pub expires_at: String,
    pub challenge: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostRequestRecordDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
    /// Alias `id` alongside `requestId` for frontend convenience.
    pub id: String,
    pub request_id: String,
    pub status: String,
    pub environment_id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub environment_public_key: String,
    pub host_key_thumbprint: String,
    pub verification_code: String,
    pub managed_tunnels_enabled: bool,
    pub reported: HostRequestReportedDto,
    pub created_at: String,
    pub last_seen_at: String,
    pub expires_at: String,
    pub decided_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListHostRequestsResponse {
    pub requests: Vec<HostRequestRecordDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApproveHostRequestPayload {
    #[serde(default)]
    pub host_key_thumbprint: Option<String>,
    #[serde(default)]
    pub verification_code: Option<String>,
}

// ---------------------------------------------------------------------------
// Redacted Activity & Webhook DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentAwarenessPhase {
    Starting,
    Running,
    WaitingForApproval,
    WaitingForInput,
    Completed,
    Failed,
    Stale,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentActivityStateDto {
    pub environment_id: String,
    pub thread_id: String,
    pub project_title: String,
    pub thread_title: String,
    pub phase: AgentAwarenessPhase,
    pub headline: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub model_title: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deep_link: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityPublishRequest {
    pub environment_id: String,
    pub thread_id: String,
    pub state: Option<AgentActivityStateDto>,
    pub proof: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityListResponse {
    pub active_count: usize,
    pub updated_at: Option<String>,
    pub activities: Vec<AgentActivityStateDto>,
    /// Alias `items` alongside `activities` for client-runtime UI compatibility.
    pub items: Vec<AgentActivityStateDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookQueuedResponse {
    pub ok: bool,
    pub queued: bool,
    pub delivery_id: String,
}

fn default_true() -> bool {
    true
}
