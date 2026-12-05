//! `DILIH_SHADOW_RAYS_BLOCKED=1` (off by default): with ray tracing off (no structures built,
//! [`super::probe_rays`]'s empty answer), the title's shadow programs (`CS_RaytraceShadows*`)
//! find every ray blocked instead of missed. Such a program marks a ray occluded only when its
//! walk ends on a triangle, so with the empty answer every ray it traces counts as lit: it
//! traces one ray in a block of pixels, and in the shade that leaves a grid of white dots on
//! walls indoors after the title's filter. With the switch a box node of an empty structure
//! has one child ([`OCCLUDER`]), a triangle that each triangle test hits just short of the
//! ray's end ([`OCCLUDER_AT`]); other nodes are missed. Nothing is read.
//!
//! From Darner (`darner-shader/src/emit/intersect.rs`, `DARNER_SHADOW_RAYS_LIT`), the same fix
//! as foxhound a71fc8e / VIctory-NVIDIA 8e53c2c5. Part of the translation: the shader cache
//! keys on the switch (every `DILIH_*` literal of this crate).

/// The child a box node of an empty structure gives a shadow ray: a triangle (kind 0) one node
/// past the structure's start (not 0, which the title's walk takes for "no hit").
pub(super) const OCCLUDER: u32 = 8;

/// Where along the ray the stand-in triangle is hit: short of its end, past its start.
pub(super) const OCCLUDER_AT: f32 = 0.996;

const NAME: &[u8] = b"CS_RaytraceShadows";

fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_SHADOW_RAYS_BLOCKED").is_some_and(|v| v == "1"))
}

/// Whether `container` holds a shadow program, by its name.
fn shadow_program(container: &[u8]) -> bool {
    container.windows(NAME.len()).any(|w| w == NAME)
}

thread_local! {
    /// Whether the program being translated on this thread takes the blocked answer ([`enter`]).
    pub(super) static HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Notes whether the program in `container` takes the blocked answer; returns the note before,
/// for [`leave`].
pub(super) fn enter(container: &[u8]) -> bool {
    HERE.replace(on() && shadow_program(container))
}

pub(super) fn leave(was: bool) {
    HERE.set(was);
}

/// Whether the program being translated takes the blocked answer, with ray tracing off.
pub(super) fn here() -> bool {
    HERE.get() && !super::hw_rt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadow_programs_are_named_and_the_switch_is_keyed_and_off() {
        assert!(shadow_program(b"x:CS_RaytraceShadows_Mixed_Wrapped"));
        assert!(!shadow_program(b"x:CS_ScreenProbes_Trace_Wrapped"));
        assert!(env!("DILIH_SHADER_SWITCHES").split(',').any(|s| s == "DILIH_SHADOW_RAYS_BLOCKED"));
        // Off unless set: no program takes it.
        if std::env::var_os("DILIH_SHADOW_RAYS_BLOCKED").is_none() {
            let was = enter(b"x:CS_RaytraceShadows_Mixed_Wrapped");
            assert!(!here());
            leave(was);
        }
    }
}
