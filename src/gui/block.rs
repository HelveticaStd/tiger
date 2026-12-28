use std::sync::{Arc, OnceLock};

use crate::block::{BV, Block, BlockItem, Comparator, Eq::Single, Field};
use crate::data::gui::{GuiTemplate, GuiType};
use crate::datacontext::DataContext;
use crate::everything::Everything;
use crate::gui::context::ContextInfo;
use crate::gui::validate::validate_property;
use crate::gui::{BuiltinWidget, GuiValidation, PropertyContainer, WidgetProperty};
use crate::helpers::{TigerHashMap, TigerHashSet};
use crate::lowercase::Lowercase;
use crate::report::{ErrorKey, err, untidy, warn};
use crate::text::Text;
use crate::token::{Loc, Token};

/// An element of a [`GuiBlock`]
#[derive(Debug, Clone)]
pub(super) enum GuiItem {
    /// A property assignment.
    Property(WidgetProperty, Token, BV),
    /// A contained widget, with the key it was declared with.
    Widget(Token, Arc<GuiBlock>),
    /// A set of specific properties for action tooltips.
    /// A property which contains other properties. It can have `Subst` blocks too.
    ComplexProperty(Arc<GuiBlock>),
    /// A property which contains a widget. It can have Subst blocks too.
    /// Recursive widgets (ones that have `recursive = yes`) are stored as normal `Property` items
    /// instead, and expanded during validation. See [`GuiBlock::expand_recursive`].
    WidgetProperty(Arc<GuiBlock>),
    /// A named block whose contents can be substituted. Will be inlined later.
    Subst(String, Arc<GuiBlock>),
    /// A named block whose contents will be inserted into any Subst of the same name.
    /// It has already been applied to the block it's in, but it's kept because the overrides in a
    /// template also apply to the block that uses the template.
    Override(Token, Arc<GuiBlock>),
    /// The contents of a template inserted with `using`.
    Template(Arc<GuiBlock>),
}

/// A processed version of a [`Block`] meant for `.gui` files.
#[derive(Debug, Clone, Default)]
pub struct GuiBlock {
    /// The widget's ultimate base type or complex property type, if known.
    /// This determines which properties are valid in this block.
    pub(super) container: Option<PropertyContainer>,
    /// The definition of the base type of this widget type.
    pub(super) base: Option<Arc<GuiBlock>>,
    /// The contents of this block.
    pub(super) items: Vec<GuiItem>,
    /// The names of all named blocks in this block, its base types, and its children.
    /// Blocks inside recursive widgets are not included. Use [`GuiBlock::has_subst`] to find those.
    substnames: TigerHashSet<String>,
    /// True if the base type or a used template does not exist, so that `substnames` is incomplete.
    substnames_incomplete: bool,
    /// True if this block will become part of another block, so that its overrides may be meant for
    /// named blocks that are not in here.
    is_partial: bool,
    /// True if an override was applied to this block or to something inside it, so that it differs
    /// from how it was written.
    is_overridden: bool,
    /// Calculated when needed, from the `Property` items. Overrides don't change those.
    context_info: OnceLock<ContextInfo>,
}

/// An indication of where this [`Block`] was found, to help with determining the metadata for the
/// resulting [`GuiBlock`].
#[derive(Debug, Clone, Copy)]
pub enum GuiBlockFrom<'a> {
    /// A template being evaluated standalone.
    Template,
    /// No parent yet; for example inside a blockoverride.
    NoParent,
    /// A widget declaration, either at the top of a file or a contained widget.
    WidgetKey(&'a Token),
    /// A widget property that contains other gui elements.
    PropertyKey(WidgetProperty),
    /// A type declaration.
    TypeBase(&'a Token),
    /// A type declaration that's a wrapper around a builtin type of the same name, like `scrollbar = scrollbar {`.
    TypeWrapper(&'a Token),
}

impl GuiBlock {
    /// Process a [`Block`] into a [`GuiBlock`].
    pub fn from_block(
        from: GuiBlockFrom,
        block: &Block,
        types: &TigerHashMap<Lowercase<'static>, GuiType>,
        templates: &TigerHashMap<Text, GuiTemplate>,
    ) -> Arc<Self> {
        enum Expecting<'a> {
            Field,
            SubstBlock,
            SubstBlockBody(&'a Token),
            BlockOverride,
            BlockOverrideBody(&'a Token),
        }
        let mut state = Expecting::Field;

        // Blank slate to work on
        let mut gui = Self {
            container: None,
            base: None,
            items: Vec::new(),
            substnames: TigerHashSet::default(),
            substnames_incomplete: false,
            is_partial: matches!(from, GuiBlockFrom::Template | GuiBlockFrom::NoParent),
            is_overridden: false,
            context_info: OnceLock::new(),
        };

        // Fill in `container` and `base` fields if known
        match from {
            GuiBlockFrom::Template | GuiBlockFrom::NoParent => (),
            GuiBlockFrom::WidgetKey(base) | GuiBlockFrom::TypeBase(base) => {
                if let Some(basetype) = types.get(&Lowercase::new(base.as_str())) {
                    gui.container = basetype.builtin(types).map(PropertyContainer::from);
                    let gui_block = basetype.gui_block(types, templates);
                    gui.substnames.clone_from(&gui_block.substnames);
                    gui.base = Some(gui_block);
                } else if BuiltinWidget::builtin_current_game(&Lowercase::new(base.as_str()))
                    .is_none()
                {
                    gui.substnames_incomplete = true;
                }
            }
            GuiBlockFrom::PropertyKey(prop) => {
                gui.container = PropertyContainer::try_from(prop).ok();
            }
            GuiBlockFrom::TypeWrapper(base) => {
                if let Some(basetype) = types.get(&Lowercase::new(base.as_str())) {
                    gui.container = basetype.builtin(types).map(PropertyContainer::from);
                }
            }
        }

        for item in block.iter_items() {
            match state {
                Expecting::Field => {
                    if let BlockItem::Field(Field(key, cmp, bv)) = item {
                        let key_lc = Lowercase::new(key.as_str());
                        if !matches!(cmp, Comparator::Equals(Single)) {
                            let msg = format!("expected `{key} =`, found `{cmp}`");
                            untidy(ErrorKey::Validation).msg(msg).loc(key).push();
                        }
                        if key_lc == "block" {
                            if let Some(value) = bv.expect_value() {
                                state = Expecting::SubstBlockBody(value);
                            }
                        } else if key_lc == "blockoverride" {
                            if let Some(value) = bv.expect_value() {
                                state = Expecting::BlockOverrideBody(value);
                            }
                        } else if key_lc == "using" {
                            if let Some(value) = bv.expect_value() {
                                if let Some(template) = templates.get(value.as_str()) {
                                    gui.inline(&template.gui_block(types, templates));
                                } else {
                                    untidy(ErrorKey::Gui).msg("template not found").loc(key).push();
                                    gui.substnames_incomplete = true;
                                }
                            }
                        } else if types.get(key_lc.as_str()).is_some()
                            || BuiltinWidget::builtin_current_game(&key_lc).is_some()
                        {
                            if let Some(block) = bv.expect_block() {
                                let guiblock = GuiBlock::from_block(
                                    GuiBlockFrom::WidgetKey(key),
                                    block,
                                    types,
                                    templates,
                                );
                                gui.substnames.extend(guiblock.substnames.iter().cloned());
                                gui.items.push(GuiItem::Widget(key.clone(), guiblock));
                            }
                        } else if let Ok(prop) = WidgetProperty::try_from(&key_lc) {
                            let validation = GuiValidation::from_property(prop);
                            if validation == GuiValidation::ComplexProperty {
                                if let Some(block) = bv.expect_block() {
                                    let guiblock = GuiBlock::from_block(
                                        GuiBlockFrom::PropertyKey(prop),
                                        block,
                                        types,
                                        templates,
                                    );
                                    gui.substnames.extend(guiblock.substnames.iter().cloned());
                                    gui.items.push(GuiItem::ComplexProperty(guiblock));
                                }
                            } else if validation == GuiValidation::Widget {
                                // If the bv is a Value (should be a template name) or if it is a
                                // Block with recursive = yes, then store it as a normal Property.
                                // Otherwise store it as a WidgetProperty.
                                // TODO: tooltipwidget is always treated as recursive
                                match bv {
                                    BV::Block(block)
                                        if !block.field_value_is("recursive", "yes")
                                            && prop != WidgetProperty::tooltipwidget =>
                                    {
                                        let guiblock = GuiBlock::from_block(
                                            GuiBlockFrom::PropertyKey(prop),
                                            block,
                                            types,
                                            templates,
                                        );
                                        gui.substnames.extend(guiblock.substnames.iter().cloned());
                                        gui.items.push(GuiItem::WidgetProperty(guiblock));
                                    }
                                    _ => {
                                        gui.items.push(GuiItem::Property(
                                            prop,
                                            key.clone(),
                                            bv.clone(),
                                        ));
                                    }
                                }
                            } else {
                                gui.items.push(GuiItem::Property(prop, key.clone(), bv.clone()));
                            }
                        } else if BuiltinWidget::try_from(&key_lc).is_ok() {
                            // If we got here, then it must be a builtin but not for Victoria 3
                            let msg = format!("builtin widget `{key}` is not used in Victoria 3");
                            err(ErrorKey::WrongGame).weak().msg(msg).loc(key).push();
                        } else {
                            let msg = format!("unknown gui field `{key}`");
                            err(ErrorKey::UnknownField).weak().msg(msg).loc(key).push();
                        }
                    } else if let Some(key) = item.expect_value() {
                        let key_lc = Lowercase::new(key.as_str());
                        if key_lc == "block" {
                            state = Expecting::SubstBlock;
                        } else if key_lc == "blockoverride" {
                            state = Expecting::BlockOverride;
                        } else {
                            warn(ErrorKey::Gui).msg("unexpected value").loc(key).push();
                        }
                    }
                }
                Expecting::SubstBlock => {
                    if let Some(name) = item.expect_value() {
                        state = Expecting::SubstBlockBody(name);
                    } else {
                        state = Expecting::Field;
                    }
                }
                Expecting::BlockOverride => {
                    if let Some(name) = item.expect_value() {
                        state = Expecting::BlockOverrideBody(name);
                    } else {
                        state = Expecting::Field;
                    }
                }
                Expecting::SubstBlockBody(name) => {
                    if let Some(block) = item.expect_block() {
                        let guiblock =
                            GuiBlock::from_block(GuiBlockFrom::NoParent, block, types, templates);
                        gui.substnames.insert(name.to_string());
                        gui.substnames.extend(guiblock.substnames.iter().cloned());
                        gui.items.push(GuiItem::Subst(name.to_string(), guiblock));
                    }
                    state = Expecting::Field;
                }
                Expecting::BlockOverrideBody(name) => {
                    if let Some(block) = item.expect_block() {
                        let guiblock =
                            GuiBlock::from_block(GuiBlockFrom::NoParent, block, types, templates);
                        gui.apply_override(name, &guiblock);
                        gui.items.push(GuiItem::Override(name.clone(), guiblock));
                    }
                    state = Expecting::Field;
                }
            }
        }
        Arc::new(gui)
    }

    /// Insert the contents of the template `other`, and apply its overrides to this block.
    fn inline(&mut self, other: &Arc<GuiBlock>) {
        self.apply_template_overrides(other);
        self.substnames.extend(other.substnames.iter().cloned());
        self.items.push(GuiItem::Template(Arc::clone(other)));
    }

    fn apply_template_overrides(&mut self, template: &GuiBlock) {
        for item in &template.items {
            match item {
                GuiItem::Override(name, gui_block) => self.apply_override(name, gui_block),
                GuiItem::Template(gui_block) => self.apply_template_overrides(gui_block),
                _ => (),
            }
        }
    }

    fn apply_override(&mut self, name: &Token, overrideblock: &Arc<GuiBlock>) {
        if !self.substnames.contains(name.as_str()) {
            return;
        }

        self.is_overridden = true;
        self.substnames.extend(overrideblock.substnames.iter().cloned());

        if let Some(base) = &mut self.base {
            Self::apply_override_arc(base, name, overrideblock);
        }

        for item in &mut self.items {
            match item {
                GuiItem::Property(_, _, _) | GuiItem::Override(_, _) => (),
                GuiItem::Subst(substname, gui) if name.is(substname) => {
                    *gui = Arc::clone(overrideblock);
                }
                GuiItem::Subst(_, gui)
                | GuiItem::Widget(_, gui)
                | GuiItem::ComplexProperty(gui)
                | GuiItem::WidgetProperty(gui)
                | GuiItem::Template(gui) => {
                    Self::apply_override_arc(gui, name, overrideblock);
                }
            }
        }
    }

    fn apply_override_arc(gui: &mut Arc<GuiBlock>, name: &Token, overrideblock: &Arc<GuiBlock>) {
        if gui.substnames.contains(name.as_str()) {
            // clones the inner GuiBlock if needed
            Arc::make_mut(gui).apply_override(name, overrideblock);
        }
    }

    /// Return the contents of a widget property that was stored as a normal `Property` because it
    /// may be recursive.
    ///
    /// This can only be used after all types and templates have been processed. Before that, a type
    /// that contains itself through such a property would be reported as a cycle.
    pub(super) fn expand_recursive(
        prop: WidgetProperty,
        bv: &BV,
        data: &Everything,
    ) -> Option<Arc<GuiBlock>> {
        if GuiValidation::from_property(prop) != GuiValidation::Widget {
            return None;
        }
        let (types, templates) = data.gui.types_and_templates();
        match bv {
            BV::Value(name) => templates.get(name.as_str()).map(|t| t.gui_block(types, templates)),
            BV::Block(block) => {
                Some(GuiBlock::from_block(GuiBlockFrom::PropertyKey(prop), block, types, templates))
            }
        }
    }

    pub(super) fn context_info(&self, data: &Everything) -> &ContextInfo {
        self.context_info.get_or_init(|| ContextInfo::new(&self.items, data))
    }

    /// Check if there is a named block `name` anywhere in this block, including inside recursive
    /// widgets. Also returns true if that can't be determined.
    ///
    /// `visited` holds the recursive widgets that were already searched.
    fn has_subst(&self, name: &str, data: &Everything, visited: &mut TigerHashSet<Loc>) -> bool {
        if self.substnames_incomplete || self.substnames.contains(name) {
            return true;
        }
        if self.base.as_ref().is_some_and(|base| base.has_subst(name, data, visited)) {
            return true;
        }
        self.items.iter().any(|item| match item {
            GuiItem::Property(prop, key, bv) => {
                GuiValidation::from_property(*prop) == GuiValidation::Widget
                    && visited.insert(key.loc)
                    && Self::expand_recursive(*prop, bv, data)
                        .is_some_and(|gui| gui.has_subst(name, data, visited))
            }
            GuiItem::Subst(substname, gui) => {
                substname == name || gui.has_subst(name, data, visited)
            }
            GuiItem::Widget(_, gui)
            | GuiItem::ComplexProperty(gui)
            | GuiItem::WidgetProperty(gui)
            | GuiItem::Override(_, gui)
            | GuiItem::Template(gui) => gui.has_subst(name, data, visited),
        })
    }

    /// Validate the property fields of this [`GuiBlock`] and all its contents.
    pub fn validate(&self, data: &Everything, dc: &mut DataContext) {
        self.validate_state_links();
        self.validate_inner(None, data, dc, true);
    }

    /// Check that every `next` in the states of this widget is the name of a state in this widget.
    fn validate_state_links(&self) {
        // Partial blocks may be used in a widget that has the missing states.
        if self.is_partial || self.substnames_incomplete {
            return;
        }
        let mut names = Vec::new();
        let mut links = Vec::new();
        self.collect_states(false, &mut names, &mut links);
        if names.iter().any(|name| name.starts_with("[")) {
            return;
        }
        for link in links {
            if !link.starts_with("[") && !names.iter().any(|name| name.is(link.as_str())) {
                let msg = format!("this widget has no state named `{link}`");
                warn(ErrorKey::Gui).weak().msg(msg).loc(link).push();
            }
        }
    }

    /// Collect the values of the `name` and `next` properties from the states of this widget.
    /// `in_state` is true if this block is part of a state.
    fn collect_states<'a>(
        &'a self,
        in_state: bool,
        names: &mut Vec<&'a Token>,
        links: &mut Vec<&'a Token>,
    ) {
        if let Some(base) = &self.base {
            base.collect_states(in_state, names, links);
        }
        for item in &self.items {
            match item {
                GuiItem::Property(WidgetProperty::name, _, BV::Value(name)) if in_state => {
                    names.push(name);
                }
                GuiItem::Property(WidgetProperty::next, _, BV::Value(link)) if in_state => {
                    links.push(link);
                }
                GuiItem::Subst(_, gui) | GuiItem::Template(gui) => {
                    gui.collect_states(in_state, names, links);
                }
                GuiItem::ComplexProperty(gui)
                    if gui.container
                        == Some(PropertyContainer::ComplexProperty(WidgetProperty::state)) =>
                {
                    gui.collect_states(true, names, links);
                }
                _ => (),
            }
        }
    }

    /// Validate a block that is contained in another one and doesn't share its datacontext.
    ///
    /// Blocks that come unchanged from a type, template or override are skipped, because they were
    /// already validated where they are written. Only a datacontext could make a difference.
    fn validate_contained(&self, data: &Everything, dc: &DataContext, is_local: bool) {
        if is_local || self.is_overridden || dc.sgui_name().is_some() {
            self.validate_state_links();
            self.validate_inner(None, data, &mut dc.clone(), is_local);
        }
    }

    /// `container` is extra information to be used if `self.container` is `None`.
    ///
    /// `dc` is shared with the parts of the same widget. Contained widgets get a copy, because their
    /// datacontexts don't apply to their siblings.
    ///
    /// `is_local` is true if this block is written inside the item being validated, and false if it
    /// comes from a type or template that the item uses. Recursive widgets and overrides are only
    /// checked where they are written. This also keeps the recursion finite.
    fn validate_inner(
        &self,
        container: Option<PropertyContainer>,
        data: &Everything,
        dc: &mut DataContext,
        is_local: bool,
    ) {
        let container = self.container.or(container);
        if let Some(base) = &self.base {
            base.validate_inner(container, data, dc, false);
        }

        for item in &self.items {
            match item {
                GuiItem::Property(prop, key, bv) => {
                    validate_property(*prop, container, key, bv, data, dc);
                    // If the bv is a Value then it's a template, which is validated separately.
                    if is_local
                        && matches!(bv, BV::Block(_))
                        && GuiValidation::from_property(*prop) == GuiValidation::Widget
                        && let Some(gui_block) = Self::expand_recursive(*prop, bv, data)
                    {
                        gui_block.validate_inner(None, data, &mut dc.clone(), true);
                    }
                }
                GuiItem::Subst(_, gui_block) => {
                    gui_block.validate_inner(container, data, dc, is_local);
                }
                GuiItem::Template(gui_block) => {
                    gui_block.validate_inner(container, data, dc, false);
                }
                GuiItem::Widget(key, gui_block) => {
                    if container
                        == Some(PropertyContainer::BuiltinWidget(BuiltinWidget::flowcontainer))
                        && let Some(PropertyContainer::BuiltinWidget(
                            inner @ (BuiltinWidget::vbox | BuiltinWidget::hbox),
                        )) = gui_block.container
                    {
                        let msg = format!("{inner} inside a flowcontainer");
                        err(ErrorKey::Crash).msg(msg).loc(key).push();
                    }
                    gui_block.validate_contained(data, dc, is_local);
                }
                GuiItem::ComplexProperty(gui_block) | GuiItem::WidgetProperty(gui_block) => {
                    gui_block.validate_contained(data, dc, is_local);
                }
                GuiItem::Override(_, _) if !is_local => (),
                GuiItem::Override(name, gui_block) => {
                    if !self.is_partial
                        && !self.has_subst(name.as_str(), data, &mut TigerHashSet::default())
                    {
                        let msg = format!("did not find block for blockoverride `{name}`");
                        warn(ErrorKey::Gui).weak().msg(msg).loc(name).push();
                    }
                    // The override may not have been applied anywhere, so validate it here too.
                    // It starts without a datacontext because that depends on where it's applied.
                    gui_block.validate_inner(None, data, &mut DataContext::new(), true);
                }
            }
        }
    }
}
