//! Shrink a Chrome accessibility tree before it is sent to a model.
//! Spec §11: the page is reduced to the accessibility tree.

#[derive(Debug, Clone)]
pub struct AxSnap {
    pub id: String,
    pub parent_id: Option<String>,
    pub role: String,
    pub name: String,
    pub value: String,
    pub ignored: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct ShrinkLimits {
    pub max_nodes: usize,
    pub max_name_chars: usize,
    pub max_chars: usize,
}

impl Default for ShrinkLimits {
    fn default() -> Self {
        Self {
            max_nodes: 80,
            max_name_chars: 80,
            max_chars: 4_000,
        }
    }
}

/// Compact text tree. Ignored, presentational, and empty generic nodes are dropped.
pub fn shrink(nodes: &[AxSnap], limits: ShrinkLimits) -> String {
    let kept: Vec<&AxSnap> = nodes.iter().filter(|node| keep(node)).collect();
    let mut children: Vec<(&str, Vec<&AxSnap>)> = Vec::new();
    for node in &kept {
        let parent = node.parent_id.as_deref().unwrap_or("");
        if let Some((_, kids)) = children.iter_mut().find(|(id, _)| *id == parent) {
            kids.push(node);
        } else {
            children.push((parent, vec![node]));
        }
    }
    let roots: Vec<&AxSnap> = kept
        .iter()
        .copied()
        .filter(|node| {
            node.parent_id
                .as_ref()
                .map(|parent| !kept.iter().any(|other| other.id == *parent))
                .unwrap_or(true)
        })
        .collect();

    let mut out = String::new();
    let mut emitted = 0usize;
    for root in roots {
        if !write_node(root, 0, &children, limits, &mut out, &mut emitted) {
            break;
        }
    }
    if emitted == 0 {
        out.push_str("(empty page)");
    }
    out
}

fn write_node(
    node: &AxSnap,
    depth: usize,
    children: &[(&str, Vec<&AxSnap>)],
    limits: ShrinkLimits,
    out: &mut String,
    emitted: &mut usize,
) -> bool {
    if *emitted >= limits.max_nodes || out.len() >= limits.max_chars {
        return false;
    }
    let mut line = "  ".repeat(depth.min(8));
    line.push_str("- ");
    line.push_str(&node.role.to_ascii_lowercase());
    let name = clip(&node.name, limits.max_name_chars);
    if !name.is_empty() {
        line.push_str(" \"");
        line.push_str(&name);
        line.push('"');
    }
    let value = clip(&node.value, limits.max_name_chars);
    if !value.is_empty() && value != name {
        line.push_str(" = \"");
        line.push_str(&value);
        line.push('"');
    }
    line.push('\n');
    if out.len() + line.len() > limits.max_chars {
        return false;
    }
    out.push_str(&line);
    *emitted += 1;
    if let Some((_, kids)) = children.iter().find(|(id, _)| *id == node.id) {
        for child in kids {
            if !write_node(child, depth + 1, children, limits, out, emitted) {
                return false;
            }
        }
    }
    true
}

fn keep(node: &AxSnap) -> bool {
    if node.ignored || node.id.is_empty() {
        return false;
    }
    let role = node.role.to_ascii_lowercase();
    let named = !node.name.trim().is_empty();
    match role.as_str() {
        "" | "none" | "presentation" | "generic" | "inlinetextbox" | "linebreak" | "listmarker"
        | "ignored" => false,
        "statictext" | "labeltext" | "img" | "image" => named,
        "button" | "link" | "textbox" | "searchbox" | "checkbox" | "radio" | "combobox"
        | "heading" | "listitem" | "menuitem" | "tab" | "switch" => true,
        "rootwebarea" | "document" | "main" => named,
        _ => named,
    }
}

fn clip(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim().replace('\n', " ");
    let count = trimmed.chars().count();
    if count <= max_chars {
        return trimmed;
    }
    let mut clipped: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
}

/// Rough token estimate used only as a budget. Not a tokenizer.
pub fn estimate_tokens(text: &str) -> u32 {
    let chars = text.chars().count() as u32;
    chars.div_ceil(4).max(if text.is_empty() { 0 } else { 1 })
}

pub fn truncate_to_tokens(text: &str, max_tokens: u32) -> String {
    if max_tokens == 0 {
        return String::new();
    }
    let max_chars = (max_tokens as usize).saturating_mul(4);
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max_chars).collect();
    clipped.push_str("\n…");
    clipped
}
