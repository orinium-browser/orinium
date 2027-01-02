//! Owned, thread-safe snapshot of the DOM.
//!
//! The live DOM tree is built with `Rc<RefCell<TreeNode>>`, which is not
//! [`Send`]. To build layout off the UI thread, we clone the tree into an
//! arena of owned nodes. Pre-order (document-order) node ids index the arena,
//! so the snapshot can be moved to a background thread and the builder walks it
//! exactly as it walked the `Rc` tree.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use crate::engine::html::HtmlNodeType;
use crate::engine::html::parser::DomTree;
use crate::engine::tree::{NodeRef, TreeNode};

/// Pre-order (document-order) id of a node in the snapshot arena.
pub type NodeId = u32;

/// A single owned snapshot node.
#[derive(Debug, Clone)]
pub struct SnapNode {
    pub kind: HtmlNodeType,
    pub children: Vec<NodeId>,
    /// Parent node id, or `None` for a snapshot root. Ancestor lookups (for
    /// example the shadow-tree a node belongs to) are a short walk up this
    /// link instead of a scan of the whole tree.
    pub parent: Option<NodeId>,
    /// Stable id the JS runtime attaches to a node when it is first exposed to
    /// scripts. Zero means the node has never been exposed. Layout only builds
    /// snapshots from the real tree and leaves this zero.
    pub dom_id: u64,
    /// The live checkedness of a checkbox or radio, resolved when the snapshot
    /// was taken: the explicit state if the script set one, otherwise the
    /// `checked` content attribute (i.e. `defaultChecked`).
    pub checked: bool,
    /// The live value of an input/textarea element, resolved when the snapshot
    /// was taken: the `value` content attribute or the live property value if
    /// the user/script mutated it.
    pub value: Option<String>,
    /// Stable node identity used to match snapshot nodes with live nodes and
    /// preserve UI component state across DOM insertions.
    pub stable_id: u64,
}

/// An owned snapshot of a DOM subtree.
///
/// Nodes are stored in pre-order so `id == index`. `roots` lists the ids of
/// top-level nodes (a snapshot has exactly one root in practice).
#[derive(Debug, Default)]
pub struct DomSnapshot {
    nodes: Vec<SnapNode>,
    roots: Vec<NodeId>,
    depth: usize,
}

impl DomSnapshot {
    /// Builds a snapshot of `root` and the matching live-node references.
    ///
    /// `dom_refs[i]` is the live DOM node for snapshot node id `i`. The refs
    /// are kept separate (and are **not** `Send`) so the UI thread can apply
    /// attribute write-backs after the background thread finished building.
    pub fn from_tree(
        root: &NodeRef<HtmlNodeType>,
    ) -> (Self, Vec<Weak<RefCell<TreeNode<HtmlNodeType>>>>) {
        let mut dom_refs = Vec::new();
        let snapshot = Self::capture(root, |node| {
            dom_refs.push(Rc::downgrade(node));
            0
        });
        (snapshot, dom_refs)
    }

    /// Builds a snapshot of a JS thread's mirror tree.
    ///
    /// `dom_ids` maps `Rc::as_ptr` addresses of mirror nodes to the stable id
    /// assigned by the JS runtime, so node identities survive the snapshot
    /// round trip. Mirrored nodes that were never exposed to scripts carry
    /// [`SnapNode::dom_id`] zero.
    pub fn from_mirror(root: &NodeRef<HtmlNodeType>, dom_ids: &HashMap<usize, u64>) -> Self {
        Self::capture(root, |node| {
            dom_ids
                .get(&(Rc::as_ptr(node) as usize))
                .copied()
                .unwrap_or(0)
        })
    }

    // Push siblings in reverse to assign pre-order ids without using the
    // thread stack. Both JS and layout must see the same ordering.
    fn capture(
        root: &NodeRef<HtmlNodeType>,
        mut dom_id: impl FnMut(&NodeRef<HtmlNodeType>) -> u64,
    ) -> Self {
        let mut nodes: Vec<SnapNode> = Vec::new();
        let mut depth = 0;
        let mut pending = vec![(Rc::clone(root), None::<NodeId>, 1)];
        while let Some((node, parent, level)) = pending.pop() {
            depth = depth.max(level);
            let id = nodes.len() as NodeId;
            if let Some(parent) = parent {
                nodes[parent as usize].children.push(id);
            }
            let borrowed = node.borrow();
            nodes.push(SnapNode {
                kind: borrowed.value.clone(),
                children: Vec::with_capacity(borrowed.children().len()),
                parent,
                dom_id: dom_id(&node),
                checked: crate::engine::html::parser::checkedness(&node),
                value: borrowed.value.get_attr("value").map(str::to_owned),
                stable_id: borrowed.stable_id(),
            });
            pending.extend(
                borrowed
                    .children()
                    .iter()
                    .rev()
                    .map(|child| (Rc::clone(child), Some(id), level + 1)),
            );
        }
        Self {
            nodes,
            roots: vec![0],
            depth,
        }
    }

    /// The external layout engine and its tree fixups recurse through boxes.
    /// Only switch stacks for deeply nested pages, on both layout threads.
    pub(crate) fn with_layout_stack<T>(&self, f: impl FnOnce() -> T) -> T {
        if self.depth <= 64 {
            return f();
        }
        let bytes_per_level = if cfg!(debug_assertions) {
            128 * 1024
        } else {
            32 * 1024
        };
        let stack = self.depth.min(4096) * bytes_per_level;
        stacker::maybe_grow(stack, stack, f)
    }

    /// Rebuilds a live DOM tree from the snapshot.
    ///
    /// The returned map keyed by `Rc::as_ptr` address pairs every non-zero
    /// [`SnapNode::dom_id`] with the freshly built node, so the caller can
    /// re-register the JS runtime's node references after committing.
    pub fn into_tree(&self) -> (DomTree, HashMap<usize, u64>) {
        // Parents precede their children, so attach and register each node
        // during the same pass over the arena.
        let mut nodes = Vec::with_capacity(self.nodes.len());
        let mut dom_ids = HashMap::new();
        for snap in &self.nodes {
            let node = TreeNode::with_stable_id(snap.kind.clone(), snap.stable_id);
            if let Some(parent) = snap.parent {
                TreeNode::add_child(&nodes[parent as usize], Rc::clone(&node));
            }
            if snap.dom_id != 0 {
                dom_ids.insert(Rc::as_ptr(&node) as usize, snap.dom_id);
            }
            nodes.push(node);
        }
        (
            DomTree::from_root(nodes.swap_remove(self.roots[0] as usize)),
            dom_ids,
        )
    }

    /// Root node ids (always a single root in practice).
    pub fn roots(&self) -> &[NodeId] {
        &self.roots
    }

    /// All snapshot nodes in pre-order (`id == index`).
    pub fn nodes(&self) -> &[SnapNode] {
        &self.nodes
    }

    /// The node with the given id.
    pub fn node(&self, id: NodeId) -> &SnapNode {
        &self.nodes[id as usize]
    }

    /// Child ids of the node with the given id.
    pub fn children(&self, id: NodeId) -> &[NodeId] {
        &self.nodes[id as usize].children
    }

    /// Parent id of the node, or `None` for a snapshot root.
    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.nodes[id as usize].parent
    }

    /// Concatenated text content of a node, including descendants.
    pub fn inner_text(&self, id: NodeId) -> String {
        let node = &self.nodes[id as usize];
        match &node.kind {
            HtmlNodeType::Text(content) => content.clone(),
            HtmlNodeType::Element { .. } | HtmlNodeType::Document => node
                .children
                .iter()
                .map(|&child| self.inner_text(child))
                .collect(),
            _ => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::html::parser::DomTree;
    use crate::engine::html::parser::Parser as HtmlParser;

    fn tree(html: &str) -> DomTree {
        HtmlParser::new(html).parse()
    }

    #[test]
    fn snapshot_is_built_in_preorder_and_is_send() {
        let dom = tree("<html><body><div><p>hi</p></div><button>ok</button></body></html>");
        let (snapshot, _dom_refs) = DomSnapshot::from_tree(&dom.root);
        let root = snapshot.roots()[0];

        // The parser wraps the tree in a Document node.
        let doc = snapshot.node(root);
        assert_eq!(doc.kind.tag_name(), None);

        // root html has the auto-inserted head and body as element children
        let html = doc.children[0];
        let html_node = snapshot.node(html);
        assert_eq!(html_node.kind.tag_name(), Some("html"));
        assert_eq!(html_node.children.len(), 2);

        // Pre-order: head comes first, then body.
        assert_eq!(
            snapshot.node(html_node.children[0]).kind.tag_name(),
            Some("head")
        );
        let body = html_node.children[1];
        assert_eq!(snapshot.node(body).kind.tag_name(), Some("body"));

        // A snapshot must be movable to another thread.
        std::thread::spawn(move || {
            let _ = snapshot.inner_text(root);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn inner_text_concatenates_descendants() {
        let dom = tree("<div><p>hello</p><p>world</p></div>");
        let (snapshot, _) = DomSnapshot::from_tree(&dom.root);
        let root = snapshot.roots()[0];
        assert_eq!(snapshot.inner_text(root), "helloworld");
    }

    #[test]
    fn dom_refs_map_node_id_to_live_node() {
        let dom = tree("<input value='a'>");
        let (snapshot, dom_refs) = DomSnapshot::from_tree(&dom.root);
        let root = snapshot.roots()[0];

        // Find the input's snapshot id anywhere below the Document root.
        fn find(snapshot: &DomSnapshot, id: NodeId, tag: &str) -> Option<NodeId> {
            if snapshot.node(id).kind.tag_name() == Some(tag) {
                return Some(id);
            }
            snapshot
                .children(id)
                .iter()
                .find_map(|&c| find(snapshot, c, tag))
        }
        let input_id = find(&snapshot, root, "input").unwrap();

        let live = dom_refs[input_id as usize].upgrade().unwrap();
        assert_eq!(live.borrow().value.tag_name(), Some("input"));
    }

    #[test]
    fn from_tree_roundtrip_preserves_structure() {
        let dom = tree("<html><body><div><p>hi</p></div><button>ok</button></body></html>");
        let (snapshot, _) = DomSnapshot::from_tree(&dom.root);
        let (rebuilt, dom_ids) = snapshot.into_tree();

        assert_eq!(rebuilt.root.borrow().value.tag_name(), None);
        assert!(dom_ids.is_empty());
        assert_eq!(
            rebuilt.root.borrow().children()[0]
                .borrow()
                .value
                .tag_name(),
            Some("html")
        );
        assert_eq!(
            rebuilt.root.borrow().children()[0].borrow().children()[0]
                .borrow()
                .value
                .tag_name(),
            Some("head")
        );
        assert_eq!(
            rebuilt.root.borrow().children()[0].borrow().children()[1]
                .borrow()
                .value
                .tag_name(),
            Some("body")
        );
        assert_eq!(rebuilt.version(), 0);
    }

    #[test]
    fn deep_dom_round_trips_without_recursive_traversal() {
        let depth = 2048;
        let dom = tree(&"<div>".repeat(depth));
        let mirror = DomSnapshot::from_mirror(&dom.root, &HashMap::new());
        assert!(mirror.depth >= depth);
        let (rebuilt, _) = mirror.into_tree();
        let (layout, refs) = DomSnapshot::from_tree(&rebuilt.root);
        assert_eq!(refs.len(), mirror.nodes().len());
        assert_eq!(layout.nodes().len(), refs.len());
        let mut count = 0;
        rebuilt.traverse(|node| {
            if node.borrow().value.tag_name() == Some("div") {
                count += 1;
            }
        });
        assert_eq!(count, depth);
    }

    #[test]
    fn from_mirror_and_into_tree_preserve_dom_ids() {
        let dom = tree("<div><p>hi</p><p>yo</p></div>");

        // Simulate the JS runtime: expose every node except the first <p>.
        let mut dom_ids = HashMap::new();
        let mut next = 1u64;
        let mut counter = 0usize;
        dom.traverse(|node| {
            if counter.is_multiple_of(2) {
                dom_ids.insert(Rc::as_ptr(node) as usize, next);
                next += 1;
            }
            counter += 1;
        });

        let snapshot = DomSnapshot::from_mirror(&dom.root, &dom_ids);
        let (rebuilt, rebuilt_ids) = snapshot.into_tree();

        assert_eq!(rebuilt_ids.len(), dom_ids.len());
        // Same addresses only by coincidence; verify the ids line up pre-order.
        let mut rebuilt_preorder: Vec<u64> = Vec::new();
        rebuilt.traverse(|node| {
            rebuilt_preorder.push(
                rebuilt_ids
                    .get(&(Rc::as_ptr(node) as usize))
                    .copied()
                    .unwrap_or(0),
            );
        });
        let mut expected: Vec<u64> = Vec::new();
        dom.traverse(|node| {
            expected.push(
                dom_ids
                    .get(&(Rc::as_ptr(node) as usize))
                    .copied()
                    .unwrap_or(0),
            );
        });
        assert_eq!(rebuilt_preorder, expected);
    }
}
