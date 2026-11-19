use strum::VariantNames;
use strum_macros::{Display, FromRepr, IntoStaticStr, VariantNames};
use thiserror::Error;

use crate::lowercase::Lowercase;

/// Widget types that are defined by the game engine and don't need to be defined in gui script.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, IntoStaticStr, VariantNames, FromRepr, Display,
)]
#[allow(non_camel_case_types)]
pub enum BuiltinWidget {
    axis,
    background,
    button,
    button_group,
    cameracontrolwidget,
    checkbutton,
    colormap_picker,
    colorpicker,
    container,
    contextmenu,
    datacontext_from_model,
    dockable_container,
    drag_drop_icon,
    drag_drop_target,
    dragdropicon,
    dragdroptarget,
    dropdown,
    dynamicgridbox,
    editbox,
    fixedgridbox,
    flowcontainer,
    game_button,
    hbox,
    icon,
    line,
    line_deprecated,
    margin_widget,
    mini_map,
    minimap,
    minimap_window,
    overlappingitembox,
    piechart,
    pieslice,
    plotline,
    portrait_button,
    progressbar,
    right_click_menu_widget,
    scrollarea,
    scrollbar,
    taborder,
    target,
    text_occluder,
    textbox,
    tools_dragdrop_widget,
    tools_keyframe_button,
    tools_keyframe_editor,
    tools_keyframe_editor_lane,
    tools_player_timeline,
    tools_table,
    tree,
    treemapchart,
    treemapslice,
    vbox,
    webwindow,
    widget,
    window,
    zoomarea,
}

#[derive(Error, Debug)]
pub enum TryBuiltinWidgetError {
    #[error("builtin widget `{0}` not found")]
    NotFound(String),
}

impl<'a> TryFrom<&Lowercase<'a>> for BuiltinWidget {
    type Error = TryBuiltinWidgetError;

    fn try_from(s: &Lowercase<'a>) -> Result<Self, Self::Error> {
        match BuiltinWidget::VARIANTS.binary_search(&s.as_str()) {
            // unwrap is safe here because of how VARIANTS is constructed
            Ok(i) => Ok(BuiltinWidget::from_repr(i).unwrap()),
            Err(_) => Err(TryBuiltinWidgetError::NotFound(s.to_string())),
        }
    }
}

impl BuiltinWidget {
    /// Return whether a builtin widget type exists in Victoria 3.
    // LAST UPDATED VIC3 VERSION 1.3.6
    pub fn valid_in_vic3(self) -> bool {
        !matches!(
            self,
            BuiltinWidget::drag_drop_icon
                | BuiltinWidget::drag_drop_target
                | BuiltinWidget::game_button
                | BuiltinWidget::dragdropicon
                | BuiltinWidget::mini_map
                | BuiltinWidget::dragdroptarget
                | BuiltinWidget::target
                | BuiltinWidget::taborder
        )
    }

    pub fn builtin_current_game(s: &Lowercase) -> Option<BuiltinWidget> {
        if let Ok(builtin) = Self::try_from(s)
            && builtin.valid_in_vic3()
        {
            return Some(builtin);
        }
        None
    }
}
