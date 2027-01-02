use crate::{plugin_catalog, plugin_host};

pub fn answer(text: &str) -> Option<String> {
    if text.starts_with('/') {
        return None;
    }
    for plugin in plugin_catalog::installed()
        .into_iter()
        .filter(|p| p.responds(text))
    {
        let reply = match plugin_host::request(&plugin, "query", &(), text) {
            Ok(r) if r.skip => continue,
            Ok(r) => r,
            Err(e) => return Some(e.into()),
        };
        if !reply.error.is_empty() {
            return Some(reply.error);
        }
        let plain = |s: String| s.replace('`', "’").replace('*', "∗");
        let mut result = plain(reply.message);
        for item in reply.items {
            result.push_str(&format!(
                "\n• **{}** — {}",
                plain(item.title),
                plain(item.detail)
            ));
        }
        return Some(result);
    }
    None
}
