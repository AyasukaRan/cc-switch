use super::{
    parse_jwt_claims, AccountLoginContext, CachedAccessToken, CodexOAuthError, CodexOAuthManager,
};
use crate::codex_config::{
    codex_auth_resolved_mode, extract_codex_id_token_subject, CodexResolvedAuthMode,
};
use crate::proxy::providers::copilot_auth::GitHubAccount;
use serde_json::Value;

impl CodexOAuthManager {
    pub(crate) async fn import_auth_json(
        &self,
        text: &str,
    ) -> Result<GitHubAccount, CodexOAuthError> {
        use CodexOAuthError::InvalidAuthJson;
        let invalid_json = || InvalidAuthJson("codex_oauth_import_invalid_json");
        let missing_tokens = || InvalidAuthJson("codex_oauth_import_missing_tokens");
        let invalid_identity = || InvalidAuthJson("codex_oauth_import_invalid_identity");
        if text.len() > 1024 * 1024 {
            return Err(InvalidAuthJson("codex_oauth_import_too_large"));
        }
        let auth: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
            .map_err(|_| invalid_json())?;
        let object = auth.as_object().ok_or_else(invalid_json)?;
        if !matches!(
            codex_auth_resolved_mode(object),
            CodexResolvedAuthMode::Chatgpt | CodexResolvedAuthMode::ChatgptAuthTokens
        ) {
            return Err(InvalidAuthJson("codex_oauth_import_wrong_mode"));
        }
        let tokens = object.get("tokens").unwrap_or(&auth);
        let token = |name: &str| {
            tokens
                .get(name)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(missing_tokens)
        };
        let id_token = token("id_token")?;
        let access_token = token("access_token")?;
        let refresh_token = token("refresh_token")?;
        let subject = extract_codex_id_token_subject(id_token).ok_or_else(invalid_identity)?;
        let identity = parse_jwt_claims(id_token).ok_or_else(invalid_identity)?;
        let access = parse_jwt_claims(access_token).unwrap_or_default();
        let workspace_ids = [
            tokens.get("account_id").and_then(Value::as_str),
            identity.workspace(),
            access.workspace(),
        ];
        let mut workspace_ids = workspace_ids
            .into_iter()
            .flatten()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let workspace = workspace_ids.next().ok_or_else(invalid_identity)?;
        for other in workspace_ids {
            if other != workspace {
                return Err(invalid_identity());
            }
        }
        if access.sub.as_deref().is_some_and(|other| other != subject) {
            return Err(invalid_identity());
        }

        // Importing an old file doesn't renew its access token or its refresh generation.
        let obtained_at_ms = object
            .get("last_refresh")
            .and_then(Value::as_str)
            .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
            .map(|date| date.timestamp_millis())
            .or_else(|| access.iat?.checked_mul(1000))
            .unwrap_or_default()
            .clamp(0, chrono::Utc::now().timestamp_millis());
        let expires_at_ms = access
            .exp
            .and_then(|exp| exp.checked_mul(1000))
            .unwrap_or_default()
            .max(0);
        self.add_account_internal(
            workspace.to_owned(),
            refresh_token.to_owned(),
            identity.email.or(access.email),
            Some(id_token.to_owned()),
            Some(CachedAccessToken {
                token: access_token.to_owned(),
                expires_at_ms,
                obtained_at_ms,
            }),
            AccountLoginContext::default(),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use serde_json::json;

    fn jwt(claims: Value) -> String {
        format!(
            "{}.{}.",
            URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        )
    }

    fn tokens(subject: &str) -> Value {
        json!({
            "account_id": "workspace",
            "id_token": jwt(json!({"sub": subject, "email": "user@example.test", "https://api.openai.com/auth": {"chatgpt_account_id": "workspace"}})),
            "access_token": jwt(json!({"sub": subject, "iat": 1_600_000_000, "exp": 1_600_001_000})),
            "refresh_token": "example-refresh"
        })
    }

    #[tokio::test]
    async fn imports_native_or_flat_tokens_and_preserves_generation_and_default() {
        let dir = tempfile::tempdir().unwrap();
        let manager = CodexOAuthManager::new(dir.path().into());
        let first_tokens = tokens("first");
        let auth = json!({
            "auth_mode": "chatgpt", "OPENAI_API_KEY": null, "tokens": first_tokens,
            "last_refresh": "2020-09-13T12:26:41Z"
        });
        let first = manager.import_auth_json(&auth.to_string()).await.unwrap();
        assert_eq!(first.login, "user@example.test");
        assert!(!first.reauth_required);
        let cache = manager.access_tokens.read().await;
        assert!(cache[&first.id].is_expiring_soon());
        assert_eq!(cache[&first.id].expires_at_ms, 1_600_001_000_000);
        assert_eq!(cache[&first.id].obtained_at_ms, 1_600_000_001_000);
        drop(cache);
        let mut previous = first_tokens.clone();
        previous["refresh_token"] = json!("stale-backup");
        assert!(matches!(
            manager.import_auth_json(&previous.to_string()).await,
            Err(CodexOAuthError::DuplicateAccount)
        ));
        let mut second_tokens = tokens("second");
        second_tokens.as_object_mut().unwrap().remove("account_id");
        let valid_access = jwt(
            json!({"sub":"second", "iat":1_600_000_000, "exp": chrono::Utc::now().timestamp() + 3600}),
        );
        second_tokens["access_token"] = json!(valid_access);
        let second = manager
            .import_auth_json(&second_tokens.to_string())
            .await
            .unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!(
            manager
                .get_valid_token_for_account(&second.id)
                .await
                .unwrap(),
            valid_access
        );
        let saved: Value =
            serde_json::from_slice(&std::fs::read(&manager.storage_path).unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let permissions = std::fs::metadata(&manager.storage_path)
                .unwrap()
                .permissions();
            assert_eq!(permissions.mode() & 0o777, 0o600);
        }
        assert_eq!(saved["default_account_id"], first.id);
        let record = &saved["accounts"][&first.id];
        assert_eq!(record["refresh_token"], "example-refresh");
        assert_eq!(record["token_updated_at_ms"], 1_600_000_001_000_i64);
        assert_eq!(
            saved["accounts"][&second.id]["token_updated_at_ms"],
            1_600_000_000_000_i64
        );
        assert!(!saved
            .to_string()
            .contains(first_tokens["access_token"].as_str().unwrap()));
    }

    #[tokio::test]
    async fn failed_persistence_leaves_no_account_or_temporary_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let manager = CodexOAuthManager::new(dir.path().into());
        std::fs::create_dir(&manager.storage_path).unwrap();
        assert!(matches!(
            manager.import_auth_json(&tokens("first").to_string()).await,
            Err(CodexOAuthError::IoError(_))
        ));
        assert!(manager.storage_path.is_dir());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        assert!(manager.accounts.read().await.is_empty());
        assert!(manager.access_tokens.read().await.is_empty());
        assert!(manager.default_account_id().await.is_none());
    }

    #[tokio::test]
    async fn invalid_mixed_or_api_key_credentials_fail_without_disclosing_input_or_saving() {
        let dir = tempfile::tempdir().unwrap();
        let manager = CodexOAuthManager::new(dir.path().into());
        let mut wrong_workspace = tokens("user");
        wrong_workspace["account_id"] = json!("secret-input");
        let mut mixed = tokens("user");
        mixed["access_token"] = json!(jwt(json!({"sub":"other-user"})));
        let mut incomplete = tokens("user");
        incomplete["refresh_token"] = json!(" ");
        let mut no_subject = tokens("user");
        no_subject["id_token"] = json!(jwt(json!({"email":"secret-input"})));
        for (text, expected) in [
            ("x".repeat(1024 * 1024 + 1), "codex_oauth_import_too_large"),
            (
                "{secret-input".to_owned(),
                "codex_oauth_import_invalid_json",
            ),
            (
                json!({"OPENAI_API_KEY":"secret-input","tokens":tokens("user")}).to_string(),
                "codex_oauth_import_wrong_mode",
            ),
            (incomplete.to_string(), "codex_oauth_import_missing_tokens"),
            (
                no_subject.to_string(),
                "codex_oauth_import_invalid_identity",
            ),
            (
                wrong_workspace.to_string(),
                "codex_oauth_import_invalid_identity",
            ),
            (mixed.to_string(), "codex_oauth_import_invalid_identity"),
        ] {
            assert_eq!(
                manager
                    .import_auth_json(&text)
                    .await
                    .unwrap_err()
                    .to_string(),
                expected
            );
        }
        assert!(manager.accounts.read().await.is_empty());
        assert!(!manager.storage_path.exists());
    }
}
