//! Characters walking their paths: a timeline of walks and pauses, played again and again.
//!
//! Where an entity is, which way it faces and how far it has walked are a pure function of the
//! clock, so the same clock gives the same motion on every run and every machine. The walk clip
//! plays by distance walked, not by time, so a planted foot moves exactly as fast as the body
//! and does not slide, whatever the walker's speed.

use alloc::vec::Vec;
use core::f32::consts::{PI, TAU};

use bevy::ecs::system::EntityCommands;
use bevy::prelude::*;

use crate::character::{Character, CharacterAnimator};
use homebase_project::{EntityFile, PathComponent, PathPoint};

/// Distance before and after a corner over which a walker turns, when it does not stop there.
const TURN_METRES: f32 = 0.35;
/// Time over which a stopping walker blends from its walk clip into its idle one, and back.
const BLEND_SECONDS: f32 = 0.3;
/// Time a standing walker takes to turn towards its next leg, at the end of its pause.
const TURN_SECONDS: f32 = 0.8;

/// Gives an entity the character and path its file asks for.
pub fn insert_npc(entity: &mut EntityCommands<'_>, file: &EntityFile) {
    if let Some(character) = &file.character {
        entity.insert(Character::new(character));
    }
    if let Some(path) = file.path.as_ref().and_then(WalkPath::new) {
        entity.insert(path);
    }
}

/// The time every path is walked at. It advances with the frame time, unless something else
/// sets it: a screenshot sets it from the frame count, so a frame always shows the same moment.
#[derive(Resource, Default)]
pub struct NpcClock {
    /// Seconds since the scene started.
    pub seconds: f64,
    /// Whether something other than the frame time sets `seconds`.
    pub manual: bool,
}

/// The systems that move the walkers, in [`Update`].
#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NpcSystems;

/// Moves the entities that have a [`WalkPath`].
pub struct NpcPlugin;

impl Plugin for NpcPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<NpcClock>().add_systems(
            Update,
            (advance_clock, walk_paths).chain().in_set(NpcSystems),
        );
    }
}

/// A path as a timeline: pauses and straight walks, from the start of its first point.
#[derive(Component, Debug)]
pub struct WalkPath {
    steps: Vec<Step>,
    /// Seconds for the whole timeline.
    period: f32,
    /// Metres walked over the whole timeline.
    distance: f32,
    start_seconds: f32,
}

#[derive(Debug)]
struct Step {
    /// Seconds from the start of the timeline.
    start: f32,
    duration: f32,
    /// Metres walked before this step.
    walked: f32,
    kind: StepKind,
}

#[derive(Debug)]
enum StepKind {
    Pause {
        at: Vec3,
        arriving_yaw: f32,
        leaving_yaw: f32,
    },
    Walk {
        from: Vec3,
        to: Vec3,
        length: f32,
        yaw: f32,
        /// The previous leg's heading, when the walker came round the corner without stopping.
        previous_yaw: Option<f32>,
        /// The next leg's heading, when the walker goes round the corner without stopping.
        next_yaw: Option<f32>,
    },
}

/// Where a walker is at a moment of its timeline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PathPose {
    /// In the parent's space.
    pub translation: Vec3,
    /// Heading about +Y; 0 faces +Z.
    pub yaw: f32,
    /// Metres walked since the clock started.
    pub walked: f32,
    /// 1 walking, 0 standing.
    pub walking: f32,
}

impl WalkPath {
    /// The timeline of a path. A path there and back is walked as a loop over its points
    /// and back; a path of one point is no walk.
    #[must_use]
    pub fn new(path: &PathComponent) -> Option<Self> {
        let mut points: Vec<&PathPoint> = Vec::new();
        for point in &path.points {
            if points
                .last()
                .is_none_or(|last| Vec3::from_array(last.point) != Vec3::from_array(point.point))
            {
                points.push(point);
            }
        }
        if !path.closed
            && let Some(inner) = points.get(1..points.len().saturating_sub(1))
        {
            let back: Vec<&PathPoint> = inner.iter().rev().copied().collect();
            points.extend(back);
        }
        if points.len() < 2 || path.metres_per_second <= 0.0 {
            return None;
        }
        let count = points.len();
        let point = |index: usize| points.get(index % count);
        let position =
            |index: usize| point(index).map_or(Vec3::ZERO, |point| Vec3::from_array(point.point));
        let yaw = |index: usize| {
            let direction = position(index + 1) - position(index);
            direction.x.atan2(direction.z)
        };
        let pause = |index: usize| point(index).map_or(0.0, |point| point.pause.max(0.0));
        let mut steps = Vec::new();
        let (mut time, mut walked) = (0.0_f32, 0.0_f32);
        for index in 0..count {
            let previous = (index + count - 1) % count;
            if pause(index) > 0.0 {
                steps.push(Step {
                    start: time,
                    duration: pause(index),
                    walked,
                    kind: StepKind::Pause {
                        at: position(index),
                        arriving_yaw: yaw(previous),
                        leaving_yaw: yaw(index),
                    },
                });
                time += pause(index);
            }
            let (from, to) = (position(index), position(index + 1));
            let length = Vec2::new(to.x - from.x, to.z - from.z).length();
            let duration = length / path.metres_per_second;
            steps.push(Step {
                start: time,
                duration,
                walked,
                kind: StepKind::Walk {
                    from,
                    to,
                    length,
                    yaw: yaw(index),
                    previous_yaw: (pause(index) == 0.0).then(|| yaw(previous)),
                    next_yaw: (pause(index + 1) == 0.0).then(|| yaw(index + 1)),
                },
            });
            time += duration;
            walked += length;
        }
        Some(Self {
            steps,
            period: time,
            distance: walked,
            start_seconds: path.start_seconds,
        })
    }

    /// Where the walker is at a time of the clock.
    #[must_use]
    pub fn pose(&self, seconds: f64) -> PathPose {
        let since_start = seconds + f64::from(self.start_seconds);
        let period = f64::from(self.period);
        let loops = (since_start / period).floor();
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a time within one period fits a f32"
        )]
        let time = loops.mul_add(-period, since_start) as f32;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "metres walked over the loops so far fit a f32 for days"
        )]
        let walked_before = (loops * f64::from(self.distance)) as f32;
        let index = self
            .steps
            .partition_point(|step| step.start <= time)
            .saturating_sub(1);
        let Some(step) = self.steps.get(index) else {
            return PathPose {
                translation: Vec3::ZERO,
                yaw: 0.0,
                walked: 0.0,
                walking: 0.0,
            };
        };
        let elapsed = (time - step.start).clamp(0.0, step.duration);
        match step.kind {
            StepKind::Pause {
                at,
                arriving_yaw,
                leaving_yaw,
            } => {
                let turn = TURN_SECONDS.min(step.duration);
                let turned = smoothstep((elapsed - (step.duration - turn)) / turn);
                let blend = BLEND_SECONDS.min(step.duration / 2.0);
                let walking = (1.0 - elapsed / blend)
                    .max((elapsed - (step.duration - blend)) / blend)
                    .clamp(0.0, 1.0);
                PathPose {
                    translation: at,
                    yaw: lerp_angle(arriving_yaw, leaving_yaw, turned),
                    walked: walked_before + step.walked,
                    walking,
                }
            }
            StepKind::Walk {
                from,
                to,
                length,
                yaw,
                previous_yaw,
                next_yaw,
            } => {
                let fraction = if step.duration > 0.0 {
                    elapsed / step.duration
                } else {
                    1.0
                };
                let travelled = fraction * length;
                let remaining = length - travelled;
                let heading = match (previous_yaw, next_yaw) {
                    (_, Some(next)) if remaining < TURN_METRES && remaining <= travelled => {
                        lerp_angle(yaw, next, 0.5 * (1.0 - remaining / TURN_METRES))
                    }
                    (Some(previous), _) if travelled < TURN_METRES => {
                        lerp_angle(previous, yaw, 0.5 + 0.5 * travelled / TURN_METRES)
                    }
                    _ => yaw,
                };
                PathPose {
                    translation: from.lerp(to, fraction),
                    yaw: heading,
                    walked: walked_before + step.walked + travelled,
                    walking: 1.0,
                }
            }
        }
    }
}

fn smoothstep(value: f32) -> f32 {
    let clamped = value.clamp(0.0, 1.0);
    clamped * clamped * 2.0f32.mul_add(-clamped, 3.0)
}

/// From `from` to `to` the short way round.
fn lerp_angle(from: f32, to: f32, fraction: f32) -> f32 {
    let difference = (to - from + PI).rem_euclid(TAU) - PI;
    difference.mul_add(fraction, from)
}

fn advance_clock(time: Res<'_, Time>, mut clock: ResMut<'_, NpcClock>) {
    if !clock.manual {
        clock.seconds += f64::from(time.delta_secs());
    }
}

fn walk_paths(
    clock: Res<'_, NpcClock>,
    mut walkers: Query<'_, '_, (&WalkPath, &mut Transform, Option<&mut CharacterAnimator>)>,
) {
    for (path, mut transform, animator) in &mut walkers {
        let pose = path.pose(clock.seconds);
        transform.translation = pose.translation;
        transform.rotation = Quat::from_rotation_y(pose.yaw);
        if let Some(mut animator) = animator {
            // A character scaled to fit its scene takes strides as long as its scale: the clip
            // plays by the distance in the character's own metres.
            animator.set_walk(pose.walked / transform.scale.y, pose.walking);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(points: &[([f32; 3], f32)], closed: bool) -> WalkPath {
        WalkPath::new(&PathComponent {
            points: points
                .iter()
                .map(|(point, pause)| PathPoint {
                    point: *point,
                    pause: *pause,
                })
                .collect(),
            closed,
            metres_per_second: 1.0,
            start_seconds: 0.0,
        })
        .unwrap()
    }

    #[test]
    fn a_path_there_and_back_returns_and_pauses_at_both_ends() {
        let walk = path(&[([0.0, 0.0, 0.0], 1.0), ([0.0, 0.0, 4.0], 2.0)], false);
        assert!(
            (walk.period - 11.0).abs() < 1e-5,
            "4 m each way and 3 s of pauses"
        );
        let pose = walk.pose(3.0);
        assert!(
            (pose.translation.z - 2.0).abs() < 1e-5,
            "halfway out at 3 s"
        );
        assert!(pose.walking > 0.99);
        assert!(pose.yaw.abs() < 1e-5, "facing +Z on the way out");
        let paused = walk.pose(6.0);
        assert!((paused.translation.z - 4.0).abs() < 1e-5);
        assert!(paused.walking < 0.01, "standing in the middle of the pause");
        let back = walk.pose(9.0);
        assert!(
            (back.translation.z - 2.0).abs() < 1e-5,
            "halfway back at 9 s"
        );
        assert!(
            (back.yaw.abs() - PI).abs() < 1e-4,
            "facing -Z on the way back"
        );
        assert!((back.walked - 6.0).abs() < 1e-4);
    }

    #[test]
    fn the_same_clock_gives_the_same_pose_and_distance_keeps_growing() {
        let walk = path(
            &[
                ([0.0, 0.0, 0.0], 0.0),
                ([3.0, 0.0, 0.0], 0.0),
                ([3.0, 0.0, 3.0], 0.5),
            ],
            true,
        );
        assert_eq!(walk.pose(123.25), walk.pose(123.25));
        let one = walk.pose(1.0);
        let later = walk.pose(1.0 + f64::from(walk.period));
        assert!((one.translation - later.translation).length() < 1e-4);
        assert!((later.walked - one.walked - walk.distance).abs() < 1e-3);
    }

    #[test]
    fn a_walker_turns_smoothly_round_a_corner_it_does_not_stop_at() {
        let walk = path(
            &[
                ([0.0, 0.0, 0.0], 1.0),
                ([0.0, 0.0, 2.0], 0.0),
                ([2.0, 0.0, 2.0], 1.0),
            ],
            false,
        );
        let at_corner = walk.pose(1.0 + 2.0);
        assert!(
            (at_corner.yaw - PI / 4.0).abs() < 1e-3,
            "half turned at the corner"
        );
        let after = walk.pose(1.0 + 2.0 + f64::from(TURN_METRES));
        assert!(
            (after.yaw - PI / 2.0).abs() < 1e-3,
            "facing +X past the turn"
        );
    }
}
