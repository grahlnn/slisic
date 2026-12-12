use super::*;
#[derive(Clone)]
pub(super) struct RemoteShareSettings {
    pub(super) enabled: bool,
    pub(super) code: String,
    pub(super) enabled_configured_by_user: bool,
    pub(super) code_configured_by_user: bool,
    pub(super) host_identity_secret: String,
    pub(super) ownership_revision: u64,
    pub(super) pending_ownership_transaction_id: String,
    pub(super) pending_ownership_expected_code: String,
    pub(super) pending_ownership_desired_code: String,
    pub(super) pending_ownership_expected_revision: u64,
}

impl Default for RemoteShareSettings {
    fn default() -> Self {
        let identity = RemoteHostIdentity::generate();
        Self {
            enabled: false,
            code: generate_remote_pairing_code(),
            enabled_configured_by_user: false,
            code_configured_by_user: false,
            host_identity_secret: identity.encoded_secret(),
            ownership_revision: 0,
            pending_ownership_transaction_id: String::new(),
            pending_ownership_expected_code: String::new(),
            pending_ownership_desired_code: String::new(),
            pending_ownership_expected_revision: 0,
        }
    }
}

impl RemoteShareSettings {
    pub(super) fn host_identity(&self) -> RemoteResult<RemoteHostIdentity> {
        RemoteHostIdentity::from_encoded_secret(&self.host_identity_secret)
            .map_err(|error| RemoteShareError::internal(error.to_string()))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, SurrealValue, Store)]
pub(super) struct PersistedRemoteShareSettings {
    pub(super) enabled: bool,
    pub(super) code: String,
    #[serde(default)]
    pub(super) enabled_configured_by_user: bool,
    #[serde(default)]
    pub(super) code_configured_by_user: bool,
    #[serde(default)]
    pub(super) host_identity_secret: String,
    #[serde(default)]
    pub(super) ownership_revision: u64,
    #[serde(default)]
    pub(super) pending_ownership_transaction_id: String,
    #[serde(default)]
    pub(super) pending_ownership_expected_code: String,
    #[serde(default)]
    pub(super) pending_ownership_desired_code: String,
    #[serde(default)]
    pub(super) pending_ownership_expected_revision: u64,
}

impl From<PersistedRemoteShareSettings> for RemoteShareSettings {
    fn from(value: PersistedRemoteShareSettings) -> Self {
        let host_identity_secret =
            RemoteHostIdentity::from_encoded_secret(&value.host_identity_secret)
                .map(|identity| identity.encoded_secret())
                .unwrap_or_else(|_| RemoteHostIdentity::generate().encoded_secret());
        Self {
            enabled: value.enabled_configured_by_user && value.enabled,
            code: normalize_remote_pairing_code(&value.code)
                .unwrap_or_else(|_| generate_remote_pairing_code()),
            enabled_configured_by_user: value.enabled_configured_by_user,
            code_configured_by_user: value.code_configured_by_user,
            host_identity_secret,
            ownership_revision: value.ownership_revision,
            pending_ownership_transaction_id: value.pending_ownership_transaction_id,
            pending_ownership_expected_code: value.pending_ownership_expected_code,
            pending_ownership_desired_code: value.pending_ownership_desired_code,
            pending_ownership_expected_revision: value.pending_ownership_expected_revision,
        }
    }
}

impl From<RemoteShareSettings> for PersistedRemoteShareSettings {
    fn from(value: RemoteShareSettings) -> Self {
        Self {
            enabled: value.enabled,
            code: value.code,
            enabled_configured_by_user: value.enabled_configured_by_user,
            code_configured_by_user: value.code_configured_by_user,
            host_identity_secret: value.host_identity_secret,
            ownership_revision: value.ownership_revision,
            pending_ownership_transaction_id: value.pending_ownership_transaction_id,
            pending_ownership_expected_code: value.pending_ownership_expected_code,
            pending_ownership_desired_code: value.pending_ownership_desired_code,
            pending_ownership_expected_revision: value.pending_ownership_expected_revision,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoteOwnershipClaimRequest {
    transaction_id: String,
    host_id: String,
    public_key: String,
    code: String,
    signature: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteOwnershipClaimResult {
    status: String,
    code: String,
    revision: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoteOwnershipChangeRequest {
    transaction_id: String,
    host_id: String,
    public_key: String,
    expected_code: String,
    desired_code: String,
    expected_revision: u64,
    signature: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteOwnershipChangeResult {
    status: String,
    code: String,
    revision: u64,
}

pub(super) fn remote_relay_ownership_url(path: &str) -> RemoteResult<reqwest::Url> {
    let base = std::env::var(REMOTE_RELAY_HOST_URL_ENV)
        .unwrap_or_else(|_| DEFAULT_REMOTE_RELAY_HOST_URL.to_string());
    let mut url = reqwest::Url::parse(&base)
        .map_err(|error| RemoteShareError::internal(error.to_string()))?;
    let next_scheme = match url.scheme() {
        "wss" => "https",
        "ws" => "http",
        "https" => "https",
        "http" => "http",
        _ => {
            return Err(RemoteShareError::internal(
                "unsupported remote relay URL scheme",
            ));
        }
    };
    url.set_scheme(next_scheme)
        .map_err(|_| RemoteShareError::internal("invalid remote relay URL scheme"))?;
    url.set_path(path);
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

async fn post_remote_ownership<T, R>(path: &str, request: &T) -> RemoteResult<R>
where
    T: Serialize,
    R: DeserializeOwned,
{
    let url = remote_relay_ownership_url(path)?;
    let body = serde_json::to_vec(request)
        .map_err(|error| RemoteShareError::internal(error.to_string()))?;
    let client = reqwest::Client::builder()
        .timeout(REMOTE_OWNERSHIP_REQUEST_TIMEOUT)
        .build()
        .map_err(|error| RemoteShareError::internal(error.to_string()))?;
    let mut last_error = None;
    for attempt in 0..2 {
        match client
            .post(url.clone())
            .header("content-type", "application/json")
            .body(body.clone())
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => {
                let bytes = response
                    .bytes()
                    .await
                    .map_err(|error| RemoteShareError::unavailable(error.to_string()))?;
                return serde_json::from_slice(&bytes)
                    .map_err(|error| RemoteShareError::internal(error.to_string()));
            }
            Ok(response) if response.status() == reqwest::StatusCode::UNAUTHORIZED => {
                return Err(RemoteShareError::unauthorized(
                    REMOTE_CODE_IDENTITY_REJECTED_ERROR,
                ));
            }
            Ok(response) => {
                last_error = Some(format!("ownership endpoint returned {}", response.status()));
            }
            Err(error) => last_error = Some(error.to_string()),
        }
        if attempt == 0 {
            sleep(Duration::from_millis(300)).await;
        }
    }
    log::warn!(
        target: REMOTE_SHARE_LOG_TARGET,
        "remote_share_ownership_request_failed error=\"{}\"",
        escape_remote_log_value(last_error.as_deref().unwrap_or("unknown"))
    );
    Err(RemoteShareError::unavailable(
        REMOTE_CODE_NETWORK_REQUIRED_ERROR,
    ))
}

impl RemoteShareRuntime {
    pub(super) async fn set_enabled(&self, enabled: bool) -> RemoteResult<RemoteShareStatus> {
        let next_settings = {
            let settings = self.lock_settings()?;
            let mut next = settings.clone();
            next.enabled = enabled;
            next.enabled_configured_by_user = true;
            next
        };
        save_remote_share_settings(next_settings.clone()).await?;
        {
            let mut settings = self.lock_settings()?;
            *settings = next_settings;
        }
        if enabled {
            self.first_slot_mirror.refresh_all();
        } else {
            self.first_slot_mirror.clear();
            self.clear_sessions()?;
            self.p2p_transport.close_all().await;
        }
        self.status()
    }

    pub(super) async fn set_code(&self, code: String) -> RemoteResult<RemoteShareStatus> {
        let desired_code = normalize_remote_pairing_code(&code)?;
        if self.has_pending_ownership_change() {
            self.reconcile_pending_ownership_change().await?;
        }
        if self.lock_settings()?.code == desired_code {
            return self.status();
        }

        let mut current = self.ensure_remote_code_ownership().await?;
        for _ in 0..2 {
            if current.code == desired_code {
                self.apply_confirmed_ownership(
                    current.code,
                    current.ownership_revision,
                    Some(true),
                )
                .await?;
                return self.status();
            }
            let identity = current.host_identity()?;
            let transaction_id = generate_ownership_transaction_id();
            let request = RemoteOwnershipChangeRequest {
                transaction_id: transaction_id.clone(),
                host_id: identity.host_id(),
                public_key: identity.encoded_public_key(),
                expected_code: current.code.clone(),
                desired_code: desired_code.clone(),
                expected_revision: current.ownership_revision,
                signature: identity.sign_code_change(
                    &transaction_id,
                    &current.code,
                    &desired_code,
                    current.ownership_revision,
                ),
            };
            self.stage_pending_ownership_change(&request).await?;
            let result: RemoteOwnershipChangeResult =
                post_remote_ownership("/v1/ownership/change", &request).await?;
            match result.status.as_str() {
                "changed" | "unchanged" => {
                    self.apply_confirmed_ownership(result.code, result.revision, Some(true))
                        .await?;
                    self.clear_sessions()?;
                    self.p2p_transport.close_all().await;
                    return self.status();
                }
                "occupied" => {
                    self.clear_pending_ownership_change().await?;
                    return Err(RemoteShareError::unauthorized(REMOTE_CODE_OCCUPIED_ERROR));
                }
                "stale_revision" => {
                    self.apply_confirmed_ownership(result.code, result.revision, None)
                        .await?;
                    current = self.lock_settings()?.clone();
                }
                _ => {
                    self.clear_pending_ownership_change().await?;
                    return Err(RemoteShareError::unauthorized(
                        REMOTE_CODE_IDENTITY_REJECTED_ERROR,
                    ));
                }
            }
        }
        Err(RemoteShareError::unavailable(
            REMOTE_CODE_NETWORK_REQUIRED_ERROR,
        ))
    }

    pub(super) async fn ensure_remote_code_ownership(&self) -> RemoteResult<RemoteShareSettings> {
        let current = self.lock_settings()?.clone();
        if current.ownership_revision > 0 {
            return Ok(current);
        }
        let identity = current.host_identity()?;
        let transaction_id = generate_ownership_transaction_id();
        let request = RemoteOwnershipClaimRequest {
            transaction_id: transaction_id.clone(),
            host_id: identity.host_id(),
            public_key: identity.encoded_public_key(),
            code: current.code.clone(),
            signature: identity.sign_code_claim(&transaction_id, &current.code),
        };
        let result: RemoteOwnershipClaimResult =
            post_remote_ownership("/v1/ownership/claim", &request).await?;
        match result.status.as_str() {
            "claimed" | "ownership_mismatch" => {
                self.apply_confirmed_ownership(result.code, result.revision, None)
                    .await?;
                Ok(self.lock_settings()?.clone())
            }
            "occupied" => Err(RemoteShareError::unauthorized(REMOTE_CODE_OCCUPIED_ERROR)),
            _ => Err(RemoteShareError::unauthorized(
                REMOTE_CODE_IDENTITY_REJECTED_ERROR,
            )),
        }
    }

    pub(super) async fn apply_confirmed_ownership(
        &self,
        code: String,
        revision: u64,
        configured_by_user: Option<bool>,
    ) -> RemoteResult<()> {
        let code = normalize_remote_pairing_code(&code)?;
        let next_settings = {
            let settings = self.lock_settings()?;
            if settings.code == code
                && settings.ownership_revision == revision
                && configured_by_user.is_none_or(|value| settings.code_configured_by_user == value)
                && settings.pending_ownership_transaction_id.is_empty()
            {
                return Ok(());
            }
            let mut next = settings.clone();
            next.code = code;
            next.ownership_revision = revision;
            next.pending_ownership_transaction_id.clear();
            next.pending_ownership_expected_code.clear();
            next.pending_ownership_desired_code.clear();
            next.pending_ownership_expected_revision = 0;
            if let Some(configured_by_user) = configured_by_user {
                next.code_configured_by_user = configured_by_user;
            }
            next
        };
        match save_remote_share_settings(next_settings.clone()).await {
            Ok(persisted) => *self.lock_settings()? = persisted,
            Err(error) => {
                *self.lock_settings()? = next_settings;
                log::warn!(
                    target: REMOTE_SHARE_LOG_TARGET,
                    "remote_share_ownership_local_persist_deferred error=\"{}\"",
                    escape_remote_log_value(&error.message)
                );
            }
        }
        Ok(())
    }

    pub(super) fn has_pending_ownership_change(&self) -> bool {
        self.lock_settings()
            .map(|settings| !settings.pending_ownership_transaction_id.is_empty())
            .unwrap_or(false)
    }

    async fn stage_pending_ownership_change(
        &self,
        request: &RemoteOwnershipChangeRequest,
    ) -> RemoteResult<()> {
        let next = {
            let settings = self.lock_settings()?;
            let mut next = settings.clone();
            next.pending_ownership_transaction_id = request.transaction_id.clone();
            next.pending_ownership_expected_code = request.expected_code.clone();
            next.pending_ownership_desired_code = request.desired_code.clone();
            next.pending_ownership_expected_revision = request.expected_revision;
            next
        };
        let persisted = save_remote_share_settings(next).await?;
        *self.lock_settings()? = persisted;
        Ok(())
    }

    async fn clear_pending_ownership_change(&self) -> RemoteResult<()> {
        let current = self.lock_settings()?.clone();
        if current.pending_ownership_transaction_id.is_empty() {
            return Ok(());
        }
        self.apply_confirmed_ownership(current.code, current.ownership_revision, None)
            .await
    }

    pub(super) async fn reconcile_pending_ownership_change(&self) -> RemoteResult<()> {
        let current = self.lock_settings()?.clone();
        if current.pending_ownership_transaction_id.is_empty() {
            return Ok(());
        }
        let identity = current.host_identity()?;
        let request = RemoteOwnershipChangeRequest {
            transaction_id: current.pending_ownership_transaction_id.clone(),
            host_id: identity.host_id(),
            public_key: identity.encoded_public_key(),
            expected_code: current.pending_ownership_expected_code.clone(),
            desired_code: current.pending_ownership_desired_code.clone(),
            expected_revision: current.pending_ownership_expected_revision,
            signature: identity.sign_code_change(
                &current.pending_ownership_transaction_id,
                &current.pending_ownership_expected_code,
                &current.pending_ownership_desired_code,
                current.pending_ownership_expected_revision,
            ),
        };
        let result: RemoteOwnershipChangeResult =
            post_remote_ownership("/v1/ownership/change", &request).await?;
        match result.status.as_str() {
            "changed" | "unchanged" | "stale_revision" => {
                self.apply_confirmed_ownership(result.code, result.revision, None)
                    .await
            }
            "occupied" | "identity_rejected" => self.clear_pending_ownership_change().await,
            _ => Err(RemoteShareError::unavailable(
                REMOTE_CODE_NETWORK_REQUIRED_ERROR,
            )),
        }
    }
}
fn generate_ownership_transaction_id() -> String {
    let mut bytes = [0_u8; 16];
    rand::rng().fill(&mut bytes);
    hex::encode(bytes)
}

async fn get_remote_share_settings() -> RemoteResult<Option<RemoteShareSettings>> {
    match Repo::<PersistedRemoteShareSettings>::get_record(remote_share_settings_record_id()).await
    {
        Ok(settings) => Ok(Some(settings.into())),
        Err(error) => match classify_db_error(&error) {
            DBError::NotFound | DBError::MissingTable(_) => Ok(None),
            other => Err(RemoteShareError::internal(other.to_string())),
        },
    }
}

async fn save_remote_share_settings(
    settings: RemoteShareSettings,
) -> RemoteResult<RemoteShareSettings> {
    let persisted = PersistedRemoteShareSettings::from(settings);
    Repo::<PersistedRemoteShareSettings>::upsert_at(remote_share_settings_record_id(), persisted)
        .await
        .map(RemoteShareSettings::from)
        .map_err(|error| RemoteShareError::internal(error.to_string()))
}

pub(super) async fn ensure_remote_share_settings() -> RemoteResult<RemoteShareSettings> {
    if let Some(settings) = get_remote_share_settings().await? {
        return save_remote_share_settings(settings).await;
    }
    save_remote_share_settings(RemoteShareSettings::default()).await
}

fn remote_share_settings_record_id() -> RecordId {
    RecordId::new(
        PersistedRemoteShareSettings::table_name(),
        REMOTE_SHARE_SETTINGS_RECORD_KEY,
    )
}

fn generate_remote_pairing_code() -> String {
    let mut rng = rand::rng();
    (0..REMOTE_PAIRING_CODE_MAX_LEN)
        .map(|_| {
            let index = rng.random_range(0..REMOTE_PAIRING_CODE_ALPHABET.len());
            REMOTE_PAIRING_CODE_ALPHABET[index] as char
        })
        .collect()
}

pub(super) fn normalize_remote_pairing_code(code: &str) -> RemoteResult<String> {
    let normalized = code
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(|ch| ch.to_uppercase())
        .take(REMOTE_PAIRING_CODE_MAX_LEN)
        .collect::<String>();
    if normalized.is_empty() {
        Err(RemoteShareError::unauthorized(
            "remote share code must contain at least one letter or digit",
        ))
    } else {
        Ok(normalized)
    }
}
