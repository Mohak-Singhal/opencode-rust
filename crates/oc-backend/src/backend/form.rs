//! Session form endpoints (`session.form.*`, `form.list`).

use oc_core::form::FormError;
use oc_server::generated::{
    FormDetail, FormInfo, FormListRequest, SessionFormCancelRequest, SessionFormCreateRequest,
    SessionFormGetRequest, SessionFormListRequest, SessionFormReplyRequest,
};
use oc_server::{ApiError, RequestContext};
use serde_json::{Value, json};

use crate::engine::Engine;
use crate::util::{defect, from_json};

use super::helpers::form_error;

impl Engine {
    pub(super) async fn session_form_list_inherent(
        &self,
        ctx: &RequestContext,
        req: SessionFormListRequest,
    ) -> Result<Vec<FormInfo>, ApiError> {
        if req.session_id != "global" {
            // `form-location.ts`: a session whose location is not live has no forms, and is not booted to find out.
            let session = self.session(&req.session_id)?;
            if !self.locations.is_live(&session.location.directory) {
                return Ok(vec![]);
            }
        }
        self.form_scope(ctx, &req.session_id).await?;
        self.app
            .forms
            .list(Some(&req.session_id))
            .into_iter()
            .map(from_json)
            .collect()
    }

    pub(super) async fn session_form_create_inherent(
        &self,
        ctx: &RequestContext,
        req: SessionFormCreateRequest,
    ) -> Result<FormInfo, ApiError> {
        self.form_scope(ctx, &req.session_id).await?;
        let mut input = serde_json::to_value(&req.body).map_err(defect)?;
        input["sessionID"] = json!(req.session_id);
        match self.app.forms.create(&input) {
            Ok(form) => from_json(form),
            Err(FormError::AlreadyExists(id)) => Err(ApiError::conflict(
                format!("Form already exists: {id}"),
                Some(id),
            )),
            Err(FormError::InvalidForm(m)) => {
                Err(ApiError::invalid_request(m).with_field("fields"))
            }
            Err(e) => Err(form_error(e)),
        }
    }

    pub(super) async fn session_form_get_inherent(
        &self,
        ctx: &RequestContext,
        req: SessionFormGetRequest,
    ) -> Result<FormDetail, ApiError> {
        self.form_scope(ctx, &req.session_id).await?;
        let mut form = self.owned_form(&req.session_id, &req.form_id)?;
        let state = self
            .app
            .forms
            .state(&req.form_id)
            .map_err(|_| ApiError::form_not_found(&req.form_id))?;
        form["state"] = state.to_json();
        from_json(form)
    }

    pub(super) async fn session_form_cancel_inherent(
        &self,
        ctx: &RequestContext,
        req: SessionFormCancelRequest,
    ) -> Result<(), ApiError> {
        self.form_scope(ctx, &req.session_id).await?;
        self.owned_form(&req.session_id, &req.form_id)?;
        self.app
            .forms
            .cancel(&req.form_id, req.message)
            .map_err(form_error)
    }

    pub(super) async fn session_form_reply_inherent(
        &self,
        ctx: &RequestContext,
        req: SessionFormReplyRequest,
    ) -> Result<(), ApiError> {
        self.form_scope(ctx, &req.session_id).await?;
        self.owned_form(&req.session_id, &req.form_id)?;
        let answer = serde_json::to_value(&req.body.answer).map_err(defect)?;
        let answer = answer.as_object().cloned().unwrap_or_default();
        self.app
            .forms
            .reply(&req.form_id, answer)
            .map_err(form_error)
    }

    pub(super) async fn form_list_inherent(
        &self,
        ctx: &RequestContext,
        _req: FormListRequest,
    ) -> Result<Vec<FormInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        // Form services are per location upstream: keep forms of sessions located here (and the
        // `global` MCP-elicitation forms).
        let here = self.locations.canonical_of(&loc.key);
        self.app
            .forms
            .list(None)
            .into_iter()
            .filter(|f| {
                let sid = f
                    .get("sessionID")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                sid == "global"
                    || self
                        .app
                        .db
                        .session_get(sid)
                        .ok()
                        .flatten()
                        .is_some_and(|s| self.locations.canonical_of(&s.location.directory) == here)
            })
            .map(from_json)
            .collect()
    }
}
