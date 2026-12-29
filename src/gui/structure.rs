//! Checks how widgets are put together: what they can contain, and how often.
//!
//! These rules were tested in the game, which logs an error when they are broken. Most are only checked
//! where something is written, because named blocks and types can be completed where they are used.

use crate::block::BV;
use crate::gui::block::GuiItem;
use crate::gui::{BuiltinWidget, GuiBlock, PropertyContainer, WidgetProperty};
use crate::helpers::TigerHashMap;
use crate::report::{ErrorKey, err, warn};
use crate::token::Token;

/// What is inside a block, including the contents of its templates.
#[derive(Default)]
struct Contents<'a> {
    widgets: Vec<(&'a Token, &'a GuiBlock)>,
    properties: Vec<&'a Token>,
    /// Can there be more, for example from a named block?
    is_open: bool,
}

impl<'a> Contents<'a> {
    fn gather(&mut self, block: &'a GuiBlock) {
        self.is_open |= block.substnames_incomplete;
        for item in &block.items {
            match item {
                GuiItem::Property(WidgetProperty::recursive, _, _) | GuiItem::Override(_, _) => (),
                GuiItem::Property(_, key, _)
                | GuiItem::ComplexProperty(key, _)
                | GuiItem::WidgetProperty(key, _) => self.properties.push(key),
                GuiItem::Widget(key, gui) => self.widgets.push((key, gui)),
                GuiItem::Subst(_, _) => self.is_open = true,
                GuiItem::Template(gui) => self.gather(gui),
            }
        }
    }
}

/// Must this property contain exactly one widget and nothing else?
fn needs_one_widget(prop: WidgetProperty) -> bool {
    matches!(
        prop,
        WidgetProperty::buttontext
            | WidgetProperty::dec_button
            | WidgetProperty::inc_button
            | WidgetProperty::item
            | WidgetProperty::scrollbar_horizontal
            | WidgetProperty::scrollbar_vertical
            | WidgetProperty::scrollwidget
            | WidgetProperty::slider
            | WidgetProperty::track
            | WidgetProperty::viewportwidget
    )
}

impl GuiBlock {
    /// Check the structure of a block. `container` is what the block is a part of. `is_local` is false
    /// if the block comes from a type or template. Then only the kinds of its widgets are checked,
    /// because those can be wrong for the place where it's used.
    pub(super) fn validate_structure(&self, container: Option<PropertyContainer>, is_local: bool) {
        let builtin = match container {
            Some(PropertyContainer::BuiltinWidget(builtin)) => Some(builtin),
            _ => None,
        };
        if is_local {
            self.validate_repeats();
            self.validate_child_names();
        }
        for item in &self.items {
            match item {
                GuiItem::Property(WidgetProperty::size, key, _)
                    if is_local
                        && matches!(
                            builtin,
                            Some(BuiltinWidget::container | BuiltinWidget::flowcontainer)
                        ) =>
                {
                    let msg = "a container can't have a size";
                    let info = "it always has the size of its contents";
                    warn(ErrorKey::Gui).msg(msg).info(info).loc(key).push();
                }
                GuiItem::Widget(key, gui) => gui.validate_as_child(key, builtin, is_local),
                GuiItem::WidgetProperty(_, gui)
                    if gui.container
                        == Some(PropertyContainer::WidgetProperty(WidgetProperty::item)) =>
                {
                    let mut contents = Contents::default();
                    contents.gather(gui);
                    for (key, child) in contents.widgets {
                        child.validate_as_child(key, builtin, is_local);
                    }
                }
                _ => (),
            }
        }
    }

    /// Check that `self`, the contents of the property `key`, is one widget if it has to be.
    pub(super) fn validate_one_widget(&self, key: &Token) {
        let Some(PropertyContainer::WidgetProperty(prop)) = self.container else { return };
        if !needs_one_widget(prop) {
            return;
        }
        let mut contents = Contents::default();
        contents.gather(self);
        let info = format!("{prop} must contain exactly one widget and no properties");
        if let [property, ..] = contents.properties[..] {
            let msg = format!("{property} can't be used directly in {prop}");
            warn(ErrorKey::Gui).msg(msg).info(info).loc(property).push();
        } else if let [_, (second, _), ..] = contents.widgets[..] {
            let msg = format!("more than one widget in {prop}");
            warn(ErrorKey::Gui).msg(msg).info(info).loc(second).push();
        } else if contents.widgets.is_empty() && !contents.is_open {
            let msg = format!("no widget in {prop}");
            warn(ErrorKey::Gui).msg(msg).info(info).loc(key).push();
        }
    }

    /// Check that this widget, which was declared with `key`, can be used in a `parent` widget.
    fn validate_as_child(&self, key: &Token, parent: Option<BuiltinWidget>, is_local: bool) {
        let Some(PropertyContainer::BuiltinWidget(builtin)) = self.container else { return };
        let is_layout = matches!(builtin, BuiltinWidget::vbox | BuiltinWidget::hbox);
        match parent {
            Some(BuiltinWidget::flowcontainer) if is_layout => {
                let msg = format!("{builtin} inside a flowcontainer");
                err(ErrorKey::Crash).msg(msg).loc(key).push();
            }
            Some(BuiltinWidget::container) if is_layout => {
                let msg = format!("{builtin} inside a container");
                warn(ErrorKey::Gui).msg(msg).loc(key).push();
            }
            Some(parent @ (BuiltinWidget::vbox | BuiltinWidget::hbox))
                if is_local && !is_layout && builtin != BuiltinWidget::background =>
            {
                for item in &self.items {
                    if let GuiItem::Property(prop, key, bv) = item
                        && moves_widget(*prop, bv)
                    {
                        let msg = format!("{prop} can't be used in a {parent}");
                        let info = format!("a {parent} arranges its contents automatically");
                        warn(ErrorKey::Gui).msg(msg).info(info).loc(key).push();
                    }
                }
            }
            _ => (),
        }
    }

    /// Check for properties that occur more than once in the same block.
    fn validate_repeats(&self) {
        let mut seen: TigerHashMap<WidgetProperty, &Token> = TigerHashMap::default();
        for item in &self.items {
            let (prop, key) = match item {
                GuiItem::Property(prop, key, _) => (*prop, key),
                GuiItem::WidgetProperty(key, gui) => match gui.container {
                    Some(PropertyContainer::WidgetProperty(prop)) => (prop, key),
                    _ => continue,
                },
                GuiItem::ComplexProperty(key, gui) => match gui.container {
                    // Others, such as `state`, can be repeated or were not tested.
                    Some(PropertyContainer::ComplexProperty(
                        prop @ (WidgetProperty::attachto
                        | WidgetProperty::click_modifiers
                        | WidgetProperty::rightclick_modifiers),
                    )) => (prop, key),
                    _ => continue,
                },
                _ => continue,
            };
            if can_repeat(prop) {
                continue;
            }
            if let Some(other) = seen.insert(prop, key) {
                let msg = format!("{prop} is used twice in the same block");
                warn(ErrorKey::DuplicateField).msg(msg).loc(key).loc_msg(other, "here").push();
            }
        }
    }

    /// Check for widgets with the same name in the same block.
    fn validate_child_names(&self) {
        let mut seen: TigerHashMap<&str, &Token> = TigerHashMap::default();
        for item in &self.items {
            if let GuiItem::Widget(_, gui) = item
                && let Some(name) = gui.own_name()
                && let Some(other) = seen.insert(name.as_str(), name)
            {
                let msg = format!("there are two widgets named `{name}` here");
                let info = "the game can only find the last one by its name";
                warn(ErrorKey::Gui)
                    .weak()
                    .msg(msg)
                    .info(info)
                    .loc(name)
                    .loc_msg(other, "the other one")
                    .push();
            }
        }
    }

    fn own_name(&self) -> Option<&Token> {
        self.items.iter().find_map(|item| match item {
            GuiItem::Property(WidgetProperty::name, _, BV::Value(name)) => {
                (!name.as_str().is_empty() && !name.starts_with("[")).then_some(name)
            }
            _ => None,
        })
    }
}

/// Does this property give a widget a different place than the default one?
fn moves_widget(prop: WidgetProperty, bv: &BV) -> bool {
    match (prop, bv) {
        (WidgetProperty::position, BV::Block(block)) => block.iter_items().any(|item| {
            let number = item.get_value().map(|token| token.as_str().trim_end_matches('%'));
            number.and_then(|number| number.parse::<f64>().ok()).is_some_and(|n| n != 0.0)
        }),
        (WidgetProperty::parentanchor, BV::Value(value)) => {
            !value.starts_with("[")
                && value.as_str().split('|').any(|part| !matches!(part.trim(), "left" | "top"))
        }
        _ => false,
    }
}

/// Can this property occur more than once in a block?
fn can_repeat(prop: WidgetProperty) -> bool {
    let is_signal = matches!(prop, WidgetProperty::onenter_signal | WidgetProperty::onleave_signal);
    (prop.to_string().starts_with("on") && !is_signal)
        || matches!(
            prop,
            WidgetProperty::addcolumn
                | WidgetProperty::addrow
                | WidgetProperty::axis_label
                | WidgetProperty::coat_of_arms
                | WidgetProperty::coat_of_arms_mask
                | WidgetProperty::datacontext
                | WidgetProperty::debug_text
                | WidgetProperty::drop_target
                | WidgetProperty::format_override
                | WidgetProperty::modify_texture
                | WidgetProperty::shortcut
                | WidgetProperty::soundeffect
                | WidgetProperty::start_sound
                | WidgetProperty::trigger_when
        )
}
