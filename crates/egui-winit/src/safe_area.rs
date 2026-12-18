#[cfg(target_os = "ios")]
pub use ios::get_safe_area_insets;
#[cfg(target_env = "ohos")]
pub use ohos::get_safe_area_insets;

#[cfg(any(target_env = "ohos", test))]
fn safe_area_insets_from_px(
    top: u32,
    left: u32,
    bottom: u32,
    right: u32,
    pixels_per_point: f32,
) -> egui::SafeAreaInsets {
    let ppp = if pixels_per_point > 0.0 && pixels_per_point.is_finite() {
        pixels_per_point
    } else {
        1.0
    };
    egui::SafeAreaInsets(egui::epaint::MarginF32 {
        top: top as f32 / ppp,
        left: left as f32 / ppp,
        right: right as f32 / ppp,
        bottom: bottom as f32 / ppp,
    })
}

#[cfg(target_env = "ohos")]
mod ohos {
    use egui::SafeAreaInsets;
    use winit::platform::ohos::WindowExtOpenHarmony as _;

    pub fn get_safe_area_insets(
        window: &winit::window::Window,
        pixels_per_point: f32,
    ) -> SafeAreaInsets {
        let insets = window.safe_area();
        super::safe_area_insets_from_px(
            insets.top,
            insets.left,
            insets.bottom,
            insets.right,
            pixels_per_point,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::safe_area_insets_from_px;
    use egui::epaint::MarginF32;

    #[test]
    fn converts_physical_safe_area_insets_to_points() {
        let insets = safe_area_insets_from_px(136, 20, 98, 40, 2.0);
        assert_eq!(
            insets.0,
            MarginF32 {
                left: 10.0,
                right: 20.0,
                top: 68.0,
                bottom: 49.0,
            },
            "physical safe-area pixels should scale by pixels_per_point"
        );
    }

    #[test]
    fn non_positive_or_non_finite_scale_falls_back_to_one() {
        let expected = MarginF32 {
            left: 12.0,
            right: 34.0,
            top: 56.0,
            bottom: 78.0,
        };
        for invalid_ppp in [0.0, -2.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                safe_area_insets_from_px(56, 12, 78, 34, invalid_ppp).0,
                expected,
                "invalid pixels_per_point {invalid_ppp} should fall back to 1.0"
            );
        }
    }
}

#[cfg(target_os = "ios")]
mod ios {
    use egui::{SafeAreaInsets, epaint::MarginF32};
    use objc2::{ClassType, rc::Retained};
    use objc2_foundation::{MainThreadMarker, NSObjectProtocol};
    use objc2_ui_kit::{UIApplication, UISceneActivationState, UIWindowScene};

    /// Gets the ios safe area insets.
    ///
    /// A safe area defines the area within a view that isn’t covered by a navigation bar, tab bar,
    /// toolbar, or other views a window might provide. Safe areas are essential for avoiding a
    /// device’s interactive and display features, like Dynamic Island on iPhone or the camera
    /// housing on some Mac models.
    ///
    /// Once winit v0.31 has been released this can be removed in favor of
    /// `winit::Window::safe_area`.
    pub fn get_safe_area_insets() -> SafeAreaInsets {
        let Some(main_thread_marker) = MainThreadMarker::new() else {
            log::error!("Getting safe area insets needs to be performed on the main thread");
            return SafeAreaInsets::default();
        };

        let app = UIApplication::sharedApplication(main_thread_marker);

        #[expect(unsafe_code)]
        unsafe {
            // Look for the first window scene that's in the foreground
            for scene in app.connectedScenes() {
                if scene.isKindOfClass(UIWindowScene::class())
                    && matches!(
                        scene.activationState(),
                        UISceneActivationState::ForegroundActive
                            | UISceneActivationState::ForegroundInactive
                    )
                {
                    // SAFETY: class kind was checked above with `isKindOfClass`
                    let window_scene = Retained::cast_unchecked::<UIWindowScene>(scene.clone());
                    if let Some(window) = window_scene.keyWindow() {
                        let insets = window.safeAreaInsets();
                        return SafeAreaInsets(MarginF32 {
                            top: insets.top as f32,
                            left: insets.left as f32,
                            right: insets.right as f32,
                            bottom: insets.bottom as f32,
                        });
                    }
                }
            }
        }

        SafeAreaInsets::default()
    }
}
