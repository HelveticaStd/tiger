//! Checks that the objects used in a window's datafunctions are supplied by a datacontext.
//!
//! A datafunction such as `[Country.GetName]` needs a `Country` from a `datacontext` or from the
//! `datamodel` that an `item` is made for, in the same widget or in one that contains it. The game
//! code also supplies some to each window.
//!
//! What the items of a datamodel are, and what the windows are supplied with, is not in the game's
//! logs. It is inferred from the vanilla gui files by `munch-gui-contexts` in `utils`. Nothing is
//! reported in places where one of the surrounding contexts is not known.

use std::sync::{Arc, LazyLock};

use crate::block::BV;
use crate::data::localization::LocaValue;
use crate::datatype::{CodeChain, Datatype, chain_type, context_uses, datamodel_source};
use crate::everything::Everything;
use crate::gui::block::GuiItem;
use crate::gui::{BuiltinWidget, GuiBlock, GuiValidation, PropertyContainer, WidgetProperty};
use crate::helpers::TigerHashSet;
use crate::parse::localization::ValueParser;
use crate::report::{ErrorKey, warn};
use crate::token::Token;
use crate::vic3::tables::datafunctions::{
    ITEM_TYPES_MAP, WINDOW_CONTEXT_TYPES, WINDOW_CONTEXTS_MAP,
};

/// If this is set, print the input for `munch-gui-contexts` instead of checking the contexts.
static DUMP: LazyLock<bool> = LazyLock::new(|| std::env::var("TIGER_DUMP_GUI_CONTEXTS").is_ok());

/// Every widget can use these.
const ALWAYS_SUPPLIED: &[&str] = &["PdxGuiFoldOut", "PdxGuiWidget", "TooltipInfo"];

/// Where the items of a datamodel come from: the type that has the function, and its name.
/// The type is `Unknown` for global functions.
type ModelSource = (Datatype, Token);

/// A place where a datafunction needs an object from a context.
#[derive(Debug, Clone)]
struct ContextUse {
    dtype: Datatype,
    token: Token,
    /// The localization key in the gui file, if `token` is in the localization.
    loca_key: Option<Token>,
}

#[derive(Debug, Clone, Default)]
struct Datamodel {
    /// This is `None` if it couldn't be determined.
    source: Option<ModelSource>,
    uses: Vec<ContextUse>,
}

/// The parts of the properties of one [`GuiBlock`] that matter for the contexts.
#[derive(Debug, Clone, Default)]
pub struct ContextInfo {
    /// The types of the `datacontext` properties. They can be `Unknown`.
    supplied: Vec<Datatype>,
    /// All uses except for those in `datamodel`.
    uses: Vec<ContextUse>,
    /// The last `datamodel`. It replaces any earlier ones, including those from the base type.
    datamodel: Option<Datamodel>,
}

impl ContextInfo {
    pub fn new(items: &[GuiItem], data: &Everything) -> Self {
        let mut info = Self::default();
        for item in items {
            if let GuiItem::Property(prop, _, BV::Value(value)) = item {
                let mut chains = Vec::new();
                let mut loca_key = None;
                if value.as_str().contains('[') {
                    collect_chains(ValueParser::new(vec![value]).parse(), &mut chains);
                } else if matches!(
                    GuiValidation::from_property(*prop),
                    GuiValidation::Text | GuiValidation::RawText
                ) && let Some(text) = data.localization.expanded_value(value.as_str())
                {
                    collect_chains(text, &mut chains);
                    loca_key = Some(value);
                }
                let mut uses = Vec::new();
                for chain in &chains {
                    context_uses(chain, data, &mut uses);
                }
                let mut uses: Vec<_> = uses
                    .into_iter()
                    .filter(|(dtype, _)| !ALWAYS_SUPPLIED.contains(&dtype.to_string().as_str()))
                    .map(|(dtype, token)| ContextUse { dtype, token, loca_key: loca_key.cloned() })
                    .collect();
                if *prop == WidgetProperty::datamodel {
                    let source = chains.first().and_then(|c| datamodel_source(c, data));
                    info.datamodel = Some(Datamodel { source, uses });
                    continue;
                }
                info.uses.append(&mut uses);
                if *prop == WidgetProperty::datacontext {
                    let dtype = chains.first().map_or(Datatype::Unknown, |c| chain_type(c, data));
                    info.supplied.push(dtype);
                }
            }
        }
        info
    }
}

fn collect_chains(value: LocaValue, chains: &mut Vec<CodeChain>) {
    match value {
        LocaValue::Concat(values) | LocaValue::CalculatedIcon(values) => {
            for value in values {
                collect_chains(value, chains);
            }
        }
        LocaValue::Code(chain, _) => chains.push(chain),
        _ => (),
    }
}

/// The contexts that are available to a widget.
#[derive(Debug, Clone, Default)]
struct Contexts {
    types: Vec<Datatype>,
    /// The datamodels of the surrounding items. Only used for `DUMP`.
    models: Vec<String>,
}

impl Contexts {
    fn supply(&mut self, dtype: Datatype) {
        if !self.types.contains(&dtype) {
            self.types.push(dtype);
        }
    }

    /// Add the context for one item of a datamodel. Returns false if its type is not known.
    fn supply_item(&mut self, model: Option<&ModelSource>) -> bool {
        let Some((owner, name)) = model else { return false };
        if *DUMP {
            self.models.push(format!("{owner}.{name}"));
            return true;
        }
        let Some(types) = ITEM_TYPES_MAP.get(&(*owner, name.as_str())) else { return false };
        for dtype in *types {
            self.supply(*dtype);
        }
        true
    }
}

/// Check the contexts in the top-level widget `block`, which was declared with `key`.
pub fn validate_contexts(block: &GuiBlock, key: &Token, name: Option<&Token>, data: &Everything) {
    let window = format!("{key} {}", name.map_or("-", |name| name.as_str()));
    let supplied = WINDOW_CONTEXTS_MAP.get(window.as_str()).copied();
    let mut checker =
        Checker { data, window, supplied, visited: TigerHashSet::default(), expanded: Vec::new() };
    checker.widget(block, Contexts::default(), key, true);
}

struct Checker<'a> {
    data: &'a Everything,
    window: String,
    /// The types that the game code supplies to this window, if it's a vanilla window.
    supplied: Option<&'static [Datatype]>,
    /// The blocks that were already checked, with the types that were available to them.
    /// Types are used many times in a window, often with the same contexts.
    visited: TigerHashSet<(usize, Vec<Datatype>)>,
    /// Keeps the expanded blocks alive so that the addresses in `visited` stay unique.
    expanded: Vec<Arc<GuiBlock>>,
}

impl Checker<'_> {
    /// Check a widget or a property that contains other properties.
    ///
    /// `site` is the innermost widget that is written in the window itself, and `is_local` is true if
    /// `block` is too.
    fn widget(&mut self, block: &GuiBlock, mut contexts: Contexts, site: &Token, is_local: bool) {
        let mut model = None;
        if !self.gather(block, &mut contexts, &mut model) {
            return;
        }
        if !*DUMP {
            let address = std::ptr::from_ref(block).addr();
            if !self.visited.insert((address, contexts.types.clone())) {
                return;
            }
        }
        for context_use in model.iter().flat_map(|model| &model.uses) {
            self.check_use(context_use, &contexts, site);
        }
        let source = model.as_ref().and_then(|model| model.source.as_ref());
        self.parts(block, &contexts, source, site, is_local);
    }

    /// Add the contexts that are supplied by the properties of a widget, and find its datamodel.
    /// Returns false if one of the contexts is not known.
    fn gather(
        &self,
        block: &GuiBlock,
        contexts: &mut Contexts,
        model: &mut Option<Datamodel>,
    ) -> bool {
        if let Some(base) = &block.base
            && !self.gather(base, contexts, model)
        {
            return false;
        }
        let info = block.context_info(self.data);
        for dtype in &info.supplied {
            if *dtype == Datatype::Unknown {
                return false;
            }
            contexts.supply(*dtype);
        }
        if info.datamodel.is_some() {
            model.clone_from(&info.datamodel);
        }
        block.items.iter().all(|item| match item {
            GuiItem::Subst(_, gui) | GuiItem::Template(gui) => self.gather(gui, contexts, model),
            GuiItem::Widget(_, gui)
                if gui.container
                    == Some(PropertyContainer::BuiltinWidget(
                        BuiltinWidget::datacontext_from_model,
                    )) =>
            {
                let mut inner = None;
                self.gather(gui, &mut Contexts::default(), &mut inner)
                    && contexts.supply_item(inner.and_then(|model| model.source).as_ref())
            }
            _ => true,
        })
    }

    /// Check the properties and the contents of a widget. This includes the parts that come from its
    /// base type and templates.
    fn parts(
        &mut self,
        block: &GuiBlock,
        contexts: &Contexts,
        model: Option<&ModelSource>,
        site: &Token,
        is_local: bool,
    ) {
        if let Some(base) = &block.base {
            self.parts(base, contexts, model, site, false);
        }
        for context_use in &block.context_info(self.data).uses {
            self.check_use(context_use, contexts, site);
        }
        for item in &block.items {
            match item {
                GuiItem::Property(prop, _, bv @ BV::Block(_)) if is_local => {
                    if let Some(gui) = GuiBlock::expand_recursive(*prop, bv, self.data) {
                        self.widget_property(&gui, contexts, model, site, true);
                        self.expanded.push(gui);
                    }
                }
                // Overrides have been applied to the blocks they are for.
                GuiItem::Property(_, _, _) | GuiItem::Override(_, _) => (),
                GuiItem::Subst(_, gui) => self.parts(gui, contexts, model, site, is_local),
                GuiItem::Template(gui) => self.parts(gui, contexts, model, site, false),
                GuiItem::Widget(key, gui) => {
                    let site = if is_local { key } else { site };
                    self.widget(gui, contexts.clone(), site, is_local);
                }
                GuiItem::ComplexProperty(_, gui) => {
                    self.widget(gui, contexts.clone(), site, is_local);
                }
                GuiItem::WidgetProperty(_, gui) => {
                    self.widget_property(gui, contexts, model, site, is_local);
                }
            }
        }
    }

    fn widget_property(
        &mut self,
        block: &GuiBlock,
        contexts: &Contexts,
        model: Option<&ModelSource>,
        site: &Token,
        is_local: bool,
    ) {
        let mut contexts = contexts.clone();
        match block.container {
            Some(PropertyContainer::WidgetProperty(WidgetProperty::item)) => {
                if !contexts.supply_item(model) {
                    return;
                }
            }
            Some(PropertyContainer::WidgetProperty(
                WidgetProperty::scrollbar_horizontal
                | WidgetProperty::scrollbar_vertical
                | WidgetProperty::scrollwidget
                | WidgetProperty::tooltipwidget,
            )) => (),
            // The others may get a context from the widget they are in.
            _ => return,
        }
        self.widget(block, contexts, site, is_local);
    }

    fn check_use(&self, context_use: &ContextUse, contexts: &Contexts, site: &Token) {
        let ContextUse { dtype, token, loca_key } = context_use;
        if contexts.types.contains(dtype) {
            return;
        }
        if *DUMP {
            let place = if loca_key.is_some() { "loca" } else { "gui" };
            let models = contexts.models.join(";");
            eprintln!("CONTEXT\t{place}\t{dtype}\t{}\t{models}", self.window);
            return;
        }
        let is_supplied = self.supplied.map_or_else(
            || WINDOW_CONTEXT_TYPES.contains(dtype),
            |supplied| supplied.contains(dtype),
        );
        if !is_supplied {
            let msg = format!("there is no datacontext here that supplies a {dtype}");
            warn(ErrorKey::Datafunctions)
                .weak()
                .msg(msg)
                .loc(token)
                .opt_loc_msg(loca_key.as_ref(), "shown by this")
                .loc_msg(site, "when used here")
                .push();
        }
    }
}
