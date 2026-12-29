use crate::engine::html::{DomTree, HtmlNodeType, Parser as HtmlParser};
use crate::engine::js::DocumentEventListener;
use crate::engine::js::JsHost;
use crate::engine::js::common::{
    dom_node, is_callable, mark_dom_dirty, node_dom_id, noop, with_host, with_host_mut,
};
use crate::engine::js::web_apis::abort::signal_is_aborted;
use crate::engine::js::web_apis::browser_env::window_dispatch_event;
use crate::engine::js::web_apis::dom::custom_elements::{
    link_custom_element_prototype, notify_subtree_connected, upgrade_custom_element,
};
use crate::engine::js::web_apis::dom::dom_exception::throw_dom_exception;
use crate::engine::js::web_apis::dom::element::HTML_NAMESPACE;
use crate::engine::js::web_apis::dom::element::{
    accessor_property, configurable_accessor_property, define_node_constants, make_comment_node,
    make_doctype_node, make_document_fragment, make_element, make_node_interface,
    make_processing_instruction_node, make_text_node, read_only_accessor_property,
    slot_assigned_elements, slot_assigned_nodes,
};
use crate::engine::js::web_apis::dom::node_iterator;
use crate::engine::js::web_apis::dom::node_iterator::{make_node_iterator, make_tree_walker};
use crate::engine::origin::Origin;
use crate::engine::permissions::Permissions;
use crate::engine::tree::{NodeRef, TreeNode};
use pixi_byte::value::jsobject::{JSObject, Property};
use pixi_byte::value::jsvalue::BoundFunctionData;
use pixi_byte::vm::VM;
use pixi_byte::{JSError, JSResult, JSValue};
use std::cell::RefCell;
use std::rc::Rc;

mod collections;
mod events;
mod factory;
mod iframe;
mod implementation;
mod interface;
mod operations;
mod properties;
mod range;
mod shadow;
mod slot;

use self::collections::*;
use self::factory::*;
use self::implementation::*;
use self::interface::*;
use self::operations::*;
use self::properties::*;
use self::range::*;
use self::slot::*;

pub(crate) use self::collections::{document_get_elements_by_class_name, live_list_iterator};
pub(crate) use self::events::{add_document_event_listener, remove_document_event_listener};
pub(crate) use self::factory::{create_element, create_text_node};
pub(crate) use self::iframe::{
    IframeDocument, install_parsed_iframe_document, make_iframe_document,
};
pub(crate) use self::interface::install_document;
pub(crate) use self::shadow::{
    expose_detached_node, expose_node, expose_node_list, expose_shadow_root,
};
