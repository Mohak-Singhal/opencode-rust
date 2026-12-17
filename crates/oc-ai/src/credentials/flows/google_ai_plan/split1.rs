use super::*;

#[async_trait]
impl OAuthMethod for GoogleAIPlan {
    fn integration_id(&self) -> String {
        INTEGRATION_ID.into()
    }

    fn info(&self) -> OAuthMethodInfo {
        OAuthMethodInfo::new(METHOD_ID, LABEL)
    }

    fn can_refresh(&self) -> bool {
        true
    }

    fn can_revoke(&self) -> bool {
        true
    }

    fn label(&self, value: &OAuthValue) -> Option<String> {
        value.meta_str("email").map(str::to_string)
    }

    async fn refresh(&self, value: OAuthValue) -> FlowResult<OAuthValue> {
        self.refresh_inner(&value).await
    }

    async fn revoke(&self, value: OAuthValue) -> FlowResult<()> {
        let form = pkce::form_encode(&[("token", value.refresh.as_str())]);
        let response = self
            .ctx
            .http
            .post(REVOKE_URL)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .timeout(Duration::from_secs(5))
            .body(form)
            .send()
            .await
            .map_err(|e| FlowError::new(e.to_string()))?;
        if response.status().as_u16() == 200 {
            Ok(())
        } else {
            Err(FlowError::new(format!(
                "Google revoke failed: HTTP {}",
                response.status().as_u16()
            )))
        }
    }

    async fn authorize(
        &self,
        _answer: FormAnswer,
        scope: CancellationToken,
    ) -> FlowResult<AuthorizeResult> {
        let reconsent = match &self.storage {
            Some(storage) => storage
                .get(RECONSENT_KEY)
                .await
                .ok()
                .flatten()
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            None => false,
        };
        let nonce = pkce::random_state();
        let key = generate_key().map_err(FlowError::new)?;
        let state = pkce::random_state();
        let pkce_pair = pkce::base64_pkce(32);
        let (once, rx) = Once::<FlowResult<Received<String>>>::new();
        let submit_once = once.clone();
        let expected_state = state.clone();
        let handler: Handler = Arc::new(move |request: Request| {
            let once = once.clone();
            let state = expected_state.clone();
            Box::pin(async move {
                let options = CallbackPageOptions::provider(PLAN_NAME);
                if request.method != "GET" || request.path != CALLBACK_PATH {
                    return Some(Response::new(404, ""));
                }
                // Only a matching state settles the sign-in (`ignoreStateMismatch`):
                // a stray request (stale tab, prefetch) must not end it.
                if request.param("state").as_deref() != Some(state.as_str()) {
                    return Some(Response::html(
                        400,
                        page::error("This link belongs to a different sign-in", &options),
                    ));
                }
                if let Some(error) = callback_error(&request) {
                    once.complete(Err(FlowError::new(error.clone())));
                    return Some(Response::html(400, page::error(&error, &options)));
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
        let redirect = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
        let mut params = vec![
            ("client_id", CLIENT_ID.to_string()),
            ("redirect_uri", redirect.clone()),
            ("response_type", "code".to_string()),
            ("scope", format!("openid email profile {QUOTA_SCOPE}")),
            ("access_type", "offline".to_string()),
            ("code_challenge", pkce_pair.challenge.clone()),
            ("code_challenge_method", "S256".to_string()),
            ("state", state.clone()),
            ("nonce", nonce.clone()),
        ];
        // Omit prompt, unless the last sign-in came back without a refresh token.
        if reconsent {
            params.push(("prompt", "consent".to_string()));
        }
        let url = format!("{AUTH_URL}?{}", pkce::form_encode(&params));
        let flow = self.clone_shallow();
        let verifier = pkce_pair.verifier.clone();
        let callback = async move {
            let received = await_deferred(rx).await?;
            let Received {
                value: code,
                responder,
            } = received;
            let result = flow.sign_in(&code, &redirect, &verifier, &nonce, key).await;
            let options = CallbackPageOptions::provider(PLAN_NAME);
            let page_response = match &result {
                Ok(_) => Response::html(200, page::success(&options)),
                Err(error) => Response::html(400, page::error(&error.message, &options)),
            };
            Received::<()>::respond(responder, page_response);
            result
        };
        let submit = crate::credentials::redirect::submit(state, submit_once, |code, _params| {
            Received::pasted(code)
        });
        Ok(
            AuthorizeResult::auto(url, "Complete Google sign-in in your browser.", callback)
                .with_submit(submit),
        )
    }
}
