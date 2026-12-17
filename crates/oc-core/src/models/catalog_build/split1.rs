use super::*;

/// Builds a plugin location's catalog through the plugin host's `provider` and `model` transforms; the first
/// build with the Copilot plugin enabled waits for its load and is redone when the load changed its state.
pub(crate) async fn build_location_catalog(
    slot: &CatalogSlot<'_>,
    inputs: &PluginInputs,
    access: &Access,
    plugins_host: Arc<crate::plugins::Plugins>,
    key: &str,
    integrations: &Arc<Integrations>,
) -> anyhow::Result<Catalog> {
    let copilot = slot.copilot;
    let litellm = slot.litellm;
    let key = key.to_string();
    let mut first = true;
    loop {
        let revision = (
            copilot_revision(copilot, &plugins_host),
            litellm_revision(litellm, &plugins_host),
        );
        let mut plugins = inputs.plugins(
            copilot.then(|| plugins_host.copilot.state(&key)),
            litellm.then(|| plugins_host.litellm.state(&key)),
        );
        let post = plugins.len() - 2;
        let (p1, k1, p2, k2) = (
            plugins_host.clone(),
            key.clone(),
            plugins_host.clone(),
            key.clone(),
        );
        let catalog = Catalog::build_staged(
            &mut plugins,
            post,
            access,
            async move |records| p1.provider_records(&k1, records).await,
            async move |models, default, records| {
                p2.model_records(&k2, models, default, records).await
            },
        )
        .await;
        if !(copilot || litellm) || !first {
            return slot.store(revision, catalog);
        }
        first = false;
        // The plugins load when the location first needs them (upstream: on
        // activation); the first build waits for those loads and is redone
        // when either changed the state.
        let mut changed = false;
        if copilot {
            let headers = catalog
                .provider(catalog::copilot::PROVIDER_ID)
                .and_then(|p| p.headers.clone());
            changed |= plugins_host
                .copilot
                .register(&key, integrations, headers)
                .await;
        }
        if litellm {
            changed |= plugins_host.litellm.register(&key, integrations).await;
        }
        if !changed {
            return slot.store(revision, catalog);
        }
    }
}
