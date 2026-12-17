use super::*;

#[async_trait]
impl OAuthMethod for LiteLLMBrowser {
    fn integration_id(&self) -> String {
        INTEGRATION_ID.into()
    }

    fn info(&self) -> OAuthMethodInfo {
        let info = OAuthMethodInfo::new(METHOD_ID, "Sign in with LiteLLM");
        if self.configured_base_url.is_some() {
            info
        } else {
            info.with_form(base_url_form())
        }
    }

    async fn authorize(
        &self,
        answer: FormAnswer,
        scope: CancellationToken,
    ) -> FlowResult<AuthorizeResult> {
        let Some(root) = self.root(&answer) else {
            return Err(FlowError::new("Enter your LiteLLM proxy URL"));
        };
        let contract = self.discover_sign_in(&root).await?;
        let state = pkce::random_state();
        let pkce_pair = pkce::base64_pkce(32);
        let (once, rx) = Once::<FlowResult<Received<String>>>::new();
        let submit_once = once.clone();
        let expected = state.clone();
        let handler: Handler = Arc::new(move |request: Request| {
            let once = once.clone();
            let state = expected.clone();
            Box::pin(async move {
                if request.method != "GET" || request.path != "/callback" {
                    return Some(Response::new(404, ""));
                }
                if let Some(error) = callback_error(&request, &state) {
                    once.complete(Err(FlowError::new(error.clone())));
                    return Some(Response::html(400, page::error(&error, &options())));
                }
                let (responder, response) = tokio::sync::oneshot::channel();
                let code = request.param("code").unwrap_or_default();
                if !once.complete(Ok(Received {
                    value: code,
                    responder: Some(responder),
                })) {
                    return Some(Response::new(409, "OAuth callback already received"));
                }
                response.await.ok()
            })
        });
        let bound = bind("127.0.0.1", 0, None).await?;
        let port = bound.port;
        bound.serve(handler, scope);
        let redirect_uri = format!("http://127.0.0.1:{port}/callback");
        let registration = json!({
            "client_name": "opencode",
            "redirect_uris": [redirect_uri],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
        });
        let registered: serde_json::Value = match self
            .post(
                &contract.registration_endpoint,
                reqwest::Body::from(serde_json::to_vec(&registration).unwrap_or_default()),
                None,
            )
            .await
        {
            Ok(response) => response
                .json()
                .await
                .map_err(|_| FlowError::new("Invalid LiteLLM registration response"))?,
            Err(PostError::Refusal(refusal)) => return Err(FlowError::new(refusal.message())),
            Err(PostError::Flow(error)) => return Err(error),
        };
        let client_id = registered
            .get("client_id")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| FlowError::new("Invalid LiteLLM registration response"))?
            .to_string();
        let url = format!(
            "{}?{}",
            contract.authorization_endpoint,
            pkce::form_encode(&[
                ("response_type", "code"),
                ("client_id", client_id.as_str()),
                ("redirect_uri", redirect_uri.as_str()),
                ("state", state.as_str()),
                ("code_challenge", pkce_pair.challenge.as_str()),
                ("code_challenge_method", "S256"),
                ("resource", contract.resource.as_str()),
            ])
        );
        let sign = SignIn {
            base_url: root.clone(),
            client_id: client_id.clone(),
            token_endpoint: contract.token_endpoint.clone(),
            revocation_endpoint: contract.revocation_endpoint.clone(),
            resource: contract.resource.clone(),
            user_id: None,
            team_id: None,
            team_name: None,
        };
        let flow = self.clone_shallow();
        let callback = async move {
            let received = await_deferred(rx).await?;
            let Received {
                value: code,
                responder,
            } = received;
            let form: Vec<(&str, &str)> = vec![
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
                ("redirect_uri", redirect_uri.as_str()),
                ("client_id", client_id.as_str()),
                ("code_verifier", pkce_pair.verifier.as_str()),
                ("resource", sign.resource.as_str()),
            ];
            let result = match flow.tokens(&sign, &form).await {
                Ok(credential) => Ok(flow.with_team_name(&root, credential).await),
                Err(PostError::Refusal(refusal)) => Err(FlowError::new(refusal.message())),
                Err(PostError::Flow(error)) => Err(error),
            };
            let page_response = match &result {
                Ok(_) => Response::html(200, page::success(&options())),
                Err(error) => Response::html(400, page::error(&error.message, &options())),
            };
            Received::<()>::respond(responder, page_response);
            result
        };
        let submit = redirect::submit(state, submit_once, |code, _params| Received::pasted(code));
        Ok(AuthorizeResult::auto(url, INSTRUCTIONS, callback).with_submit(submit))
    }

    fn can_refresh(&self) -> bool {
        true
    }

    async fn refresh(&self, value: OAuthValue) -> FlowResult<OAuthValue> {
        let Some(sign) = decode_sign_in(value.metadata.as_ref()) else {
            return Err(FlowError::new(format!(
                "{RENEWAL_REFUSED_PREFIX} (the sign-in is missing its LiteLLM details). Sign in with LiteLLM again."
            )));
        };
        let form: Vec<(&str, &str)> = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", value.refresh.as_str()),
            ("client_id", sign.client_id.as_str()),
            ("resource", sign.resource.as_str()),
        ];
        match self.tokens(&sign, &form).await {
            Ok(credential) => Ok(credential),
            Err(PostError::Refusal(refusal))
                if refusal.code.as_deref() == Some("invalid_grant") =>
            {
                Err(FlowError::new(format!(
                    "{RENEWAL_REFUSED_PREFIX} ({}). Sign in with LiteLLM again.",
                    refusal.reason
                )))
            }
            Err(PostError::Refusal(refusal)) => Err(FlowError::new(refusal.message())),
            Err(PostError::Flow(error)) => Err(error),
        }
    }

    fn can_revoke(&self) -> bool {
        true
    }

    async fn revoke(&self, value: OAuthValue) -> FlowResult<()> {
        let Some(sign) = decode_sign_in(value.metadata.as_ref()) else {
            return Ok(());
        };
        let form = pkce::form_encode(&[
            ("token", value.refresh.as_str()),
            ("token_type_hint", "refresh_token"),
            ("client_id", sign.client_id.as_str()),
        ]);
        match self
            .post(
                &sign.revocation_endpoint,
                reqwest::Body::from(form),
                Some(Duration::from_secs(5)),
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(PostError::Refusal(refusal)) => Err(FlowError::new(refusal.message())),
            Err(PostError::Flow(error)) => Err(error),
        }
    }

    fn label(&self, value: &OAuthValue) -> Option<String> {
        let sign = decode_sign_in(value.metadata.as_ref())?;
        let parts: Vec<String> = [sign.user_id, sign.team_name.or(sign.team_id)]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect();
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" · "))
        }
    }
}
