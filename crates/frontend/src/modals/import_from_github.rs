use bridge::{handle::BackendHandle, message::MessageToBackend, modal_action::ModalAction};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, WindowExt,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputState},
};

pub fn open_import_from_github(backend_handle: BackendHandle, window: &mut Window, cx: &mut App) {
    let link_input_state = cx.new(|cx| InputState::new(window, cx).placeholder("https://github.com/owner/repository"));

    window.open_dialog(cx, move |dialog, _, cx| {
        let link = link_input_state.read(cx).value();
        let link = link.trim();

        dialog
            .overlay_closable(false)
            .title(t::import::from::pakku_github())
            .child(crate::labelled(t::import::from::pakku_github::link(), Input::new(&link_input_state)))
            .footer(
                h_flex()
                    .gap_2()
                    .w_full()
                    .child(
                        Button::new("cancel")
                            .flex_1()
                            .label(t::common::cancel())
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("import")
                            .flex_1()
                            .success()
                            .label(t::import::label())
                            .disabled(link.is_empty())
                            .on_click({
                                let backend_handle = backend_handle.clone();
                                let link: std::sync::Arc<str> = link.into();
                                move |_, window, cx| {
                                    let modal_action = ModalAction::default();

                                    window.close_dialog(cx);
                                    backend_handle.send(MessageToBackend::CreateInstanceFromGithub {
                                        link: link.clone(),
                                        modal_action: modal_action.clone(),
                                    });
                                    crate::modals::generic::show_modal(
                                        window,
                                        cx,
                                        t::import::from::pakku_github().into(),
                                        t::import::error_importing().into(),
                                        modal_action,
                                    );
                                }
                            }),
                    ),
            )
    });
}
