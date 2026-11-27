use std::{
    error::Error,
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

use tauri::{
    plugin::{Builder as PluginBuilder, TauriPlugin},
    Manager, PhysicalPosition, PhysicalSize, Runtime, Window, WindowEvent,
};

type GeometryResult<T> = Result<T, Box<dyn Error>>;

const MAIN_WINDOW_LABEL: &str = "main";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Geometry {
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WorkArea {
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MonitorKey {
    work_area: WorkArea,
    scale_factor: u64,
}

impl MonitorKey {
    fn same_display(self, other: Self) -> bool {
        self.work_area == other.work_area
    }
}

#[derive(Clone, Copy, Default)]
struct BoundsState {
    monitor: Option<MonitorKey>,
    minimum: Option<Option<PhysicalSize<u32>>>,
}

#[derive(Clone, Copy)]
struct AppliedBounds {
    monitor: MonitorKey,
    minimum: Option<Option<PhysicalSize<u32>>>,
}

pub(crate) fn plugin<R: Runtime>() -> TauriPlugin<R> {
    PluginBuilder::new("window-geometry")
        .on_webview_ready(|webview| {
            let window = webview.window();
            if window.label() != MAIN_WINDOW_LABEL {
                return;
            }

            let minimum = window
                .app_handle()
                .config()
                .app
                .windows
                .iter()
                .find(|config| config.label == window.label())
                .map(|config| (config.min_width, config.min_height));
            let Some((minimum_width, minimum_height)) = minimum else {
                eprintln!(
                    "window geometry: no window configuration for {}",
                    window.label()
                );
                return;
            };

            let initial = match apply_bounds(&window, minimum_width, minimum_height, None, true) {
                Ok(applied) => BoundsState {
                    monitor: Some(applied.monitor),
                    minimum: applied.minimum,
                },
                Err(error) => {
                    eprintln!("window geometry: initial bounds failed: {error}");
                    BoundsState::default()
                }
            };
            observe_changes(window, minimum_width, minimum_height, initial);
        })
        .build()
}

fn observe_changes<R: Runtime>(
    window: Window<R>,
    minimum_width: Option<f64>,
    minimum_height: Option<f64>,
    initial: BoundsState,
) {
    let state = Arc::new(Mutex::new(initial));
    let correcting = Arc::new(AtomicBool::new(false));
    let event_window = window.clone();

    window.on_window_event(move |event| {
        if !matches!(
            event,
            WindowEvent::Moved(_)
                | WindowEvent::Resized(_)
                | WindowEvent::ScaleFactorChanged { .. }
        ) {
            return;
        }
        if correcting.swap(true, Ordering::AcqRel) {
            return;
        }

        let result: GeometryResult<()> = (|| {
            let previous = *state
                .lock()
                .map_err(|_| invalid_geometry("window bounds state was poisoned"))?;
            let monitor = current_monitor_key(&event_window)?;
            let position = match event {
                WindowEvent::Moved(position) => *position,
                _ => event_window.outer_position()?,
            };
            let size = event_window.outer_size()?;
            let visible = intersects_any_work_area(&event_window, position, size)?;

            let trigger = match event {
                WindowEvent::Resized(_) => Trigger::Resized,
                WindowEvent::ScaleFactorChanged { .. } => Trigger::ScaleFactorChanged,
                _ => Trigger::Moved,
            };
            let (should_apply, clamp_position) =
                correction(trigger, previous.monitor, monitor, visible);
            if !should_apply {
                return Ok(());
            }

            let applied = apply_bounds(
                &event_window,
                minimum_width,
                minimum_height,
                previous.minimum,
                clamp_position,
            )?;
            let mut state = state
                .lock()
                .map_err(|_| invalid_geometry("window bounds state was poisoned"))?;
            state.monitor = Some(applied.monitor);
            state.minimum = applied.minimum;
            Ok(())
        })();

        correcting.store(false, Ordering::Release);
        if let Err(error) = result {
            eprintln!("window geometry: live bounds update failed: {error}");
        }
    });
}

#[derive(Clone, Copy)]
enum Trigger {
    Resized,
    ScaleFactorChanged,
    Moved,
}

fn correction(
    trigger: Trigger,
    previous: Option<MonitorKey>,
    monitor: MonitorKey,
    visible: bool,
) -> (bool, bool) {
    match trigger {
        Trigger::Resized => (true, !visible),
        Trigger::ScaleFactorChanged => {
            let same_display = previous.is_some_and(|old| old.same_display(monitor));
            (true, same_display || !visible)
        }
        Trigger::Moved => {
            if previous != Some(monitor) || !visible {
                (true, !visible)
            } else {
                (false, false)
            }
        }
    }
}

fn apply_bounds<R: Runtime>(
    window: &Window<R>,
    minimum_width: Option<f64>,
    minimum_height: Option<f64>,
    previous_minimum: Option<Option<PhysicalSize<u32>>>,
    clamp_position: bool,
) -> GeometryResult<AppliedBounds> {
    let monitor = match window.current_monitor()? {
        Some(monitor) => monitor,
        None => window
            .primary_monitor()?
            .ok_or_else(|| invalid_geometry("no current or primary monitor is available"))?,
    };
    let monitor_area = monitor.work_area();
    let work_area = WorkArea {
        position: monitor_area.position,
        size: monitor_area.size,
    };
    let key = MonitorKey {
        work_area,
        scale_factor: monitor.scale_factor().to_bits(),
    };

    if window.is_minimized()? || window.is_maximized()? || window.is_fullscreen()? {
        return Ok(AppliedBounds {
            monitor: key,
            minimum: previous_minimum,
        });
    }
    if work_area.size.width == 0 || work_area.size.height == 0 {
        return Err(invalid_geometry("monitor work area has zero dimensions"));
    }

    let scale_factor = monitor.scale_factor();
    if !scale_factor.is_finite() || scale_factor <= 0.0 {
        return Err(invalid_geometry("monitor scale factor is invalid"));
    }

    let inner_size = window.inner_size()?;
    let outer_size = window.outer_size()?;
    let frame = PhysicalSize {
        width: outer_size.width.saturating_sub(inner_size.width),
        height: outer_size.height.saturating_sub(inner_size.height),
    };
    let maximum_inner = PhysicalSize {
        width: work_area.size.width.saturating_sub(frame.width),
        height: work_area.size.height.saturating_sub(frame.height),
    };
    if maximum_inner.width == 0 || maximum_inner.height == 0 {
        return Err(invalid_geometry(
            "monitor work area cannot contain window decorations",
        ));
    }

    let minimum = physical_minimum(minimum_width, minimum_height, scale_factor, maximum_inner)?;
    if previous_minimum != Some(minimum) {
        window.set_min_size(minimum)?;
    }

    let inner_minimum = minimum.unwrap_or(PhysicalSize {
        width: 1,
        height: 1,
    });
    let minimum_outer = PhysicalSize {
        width: inner_minimum.width + frame.width,
        height: inner_minimum.height + frame.height,
    };
    let geometry = Geometry {
        position: window.outer_position()?,
        size: outer_size,
    };
    let Some(bounded) = fit_geometry(geometry, work_area, minimum_outer, clamp_position) else {
        return Err(invalid_geometry("monitor work area is empty"));
    };
    let bounded_inner = PhysicalSize {
        width: bounded.size.width.saturating_sub(frame.width).max(1),
        height: bounded.size.height.saturating_sub(frame.height).max(1),
    };

    if bounded_inner != inner_size {
        window.set_size(bounded_inner)?;
    }
    if clamp_position && bounded.position != geometry.position {
        window.set_position(bounded.position)?;
    }

    Ok(AppliedBounds {
        monitor: key,
        minimum: Some(minimum),
    })
}

fn physical_minimum(
    logical_width: Option<f64>,
    logical_height: Option<f64>,
    scale_factor: f64,
    maximum: PhysicalSize<u32>,
) -> GeometryResult<Option<PhysicalSize<u32>>> {
    if maximum.width == 0 || maximum.height == 0 {
        return Err(invalid_geometry("maximum window size has zero dimensions"));
    }
    if !scale_factor.is_finite() || scale_factor <= 0.0 {
        return Err(invalid_geometry("monitor scale factor is invalid"));
    }
    if logical_width.is_none() && logical_height.is_none() {
        return Ok(None);
    }

    let convert = |logical: Option<f64>, maximum: u32| -> GeometryResult<u32> {
        let Some(logical) = logical else {
            return Ok(1);
        };
        if !logical.is_finite() || logical < 0.0 {
            return Err(invalid_geometry("configured minimum size is invalid"));
        }
        let physical = (logical * scale_factor).ceil();
        if physical.is_infinite() {
            return Ok(maximum);
        }
        Ok((physical.max(1.0).min(f64::from(maximum))) as u32)
    };

    Ok(Some(PhysicalSize {
        width: convert(logical_width, maximum.width)?,
        height: convert(logical_height, maximum.height)?,
    }))
}

fn fit_geometry(
    geometry: Geometry,
    work_area: WorkArea,
    minimum: PhysicalSize<u32>,
    clamp_position: bool,
) -> Option<Geometry> {
    if work_area.size.width == 0 || work_area.size.height == 0 {
        return None;
    }

    let size = PhysicalSize {
        width: geometry.size.width.max(1).clamp(
            minimum.width.max(1).min(work_area.size.width),
            work_area.size.width,
        ),
        height: geometry.size.height.max(1).clamp(
            minimum.height.max(1).min(work_area.size.height),
            work_area.size.height,
        ),
    };
    let position = if clamp_position {
        PhysicalPosition {
            x: clamp_axis(
                geometry.position.x,
                work_area.position.x,
                work_area.size.width,
                size.width,
            ),
            y: clamp_axis(
                geometry.position.y,
                work_area.position.y,
                work_area.size.height,
                size.height,
            ),
        }
    } else {
        geometry.position
    };

    Some(Geometry { position, size })
}

fn clamp_axis(position: i32, origin: i32, extent: u32, size: u32) -> i32 {
    let minimum = i64::from(origin);
    let maximum = minimum + i64::from(extent) - i64::from(size);
    i64::from(position)
        .clamp(minimum, maximum)
        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

fn current_monitor_key<R: Runtime>(window: &Window<R>) -> GeometryResult<MonitorKey> {
    let monitor = match window.current_monitor()? {
        Some(monitor) => monitor,
        None => window
            .primary_monitor()?
            .ok_or_else(|| invalid_geometry("no current or primary monitor is available"))?,
    };
    let area = monitor.work_area();
    Ok(MonitorKey {
        work_area: WorkArea {
            position: area.position,
            size: area.size,
        },
        scale_factor: monitor.scale_factor().to_bits(),
    })
}

fn intersects_any_work_area<R: Runtime>(
    window: &Window<R>,
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
) -> GeometryResult<bool> {
    for monitor in window.available_monitors()? {
        let area = monitor.work_area();
        if rectangles_intersect(position, size, area.position, area.size) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn rectangles_intersect(
    first_position: PhysicalPosition<i32>,
    first_size: PhysicalSize<u32>,
    second_position: PhysicalPosition<i32>,
    second_size: PhysicalSize<u32>,
) -> bool {
    let first_left = i64::from(first_position.x);
    let first_top = i64::from(first_position.y);
    let first_right = first_left + i64::from(first_size.width);
    let first_bottom = first_top + i64::from(first_size.height);
    let second_left = i64::from(second_position.x);
    let second_top = i64::from(second_position.y);
    let second_right = second_left + i64::from(second_size.width);
    let second_bottom = second_top + i64::from(second_size.height);

    first_left < second_right
        && second_left < first_right
        && first_top < second_bottom
        && second_top < first_bottom
}

fn invalid_geometry(message: &'static str) -> Box<dyn Error> {
    Box::new(io::Error::new(io::ErrorKind::InvalidData, message))
}

#[cfg(test)]
mod tests {
    use super::{
        correction, fit_geometry, physical_minimum, rectangles_intersect, Geometry, MonitorKey,
        Trigger, WorkArea,
    };
    use tauri::{PhysicalPosition, PhysicalSize};

    fn geometry(x: i32, y: i32, width: u32, height: u32) -> Geometry {
        Geometry {
            position: PhysicalPosition { x, y },
            size: PhysicalSize { width, height },
        }
    }

    fn work_area(x: i32, y: i32, width: u32, height: u32) -> WorkArea {
        WorkArea {
            position: PhysicalPosition { x, y },
            size: PhysicalSize { width, height },
        }
    }

    #[test]
    fn keeps_valid_geometry_unchanged() {
        let current = geometry(100, 80, 800, 600);
        assert_eq!(
            fit_geometry(
                current,
                work_area(0, 0, 1920, 1080),
                PhysicalSize {
                    width: 760,
                    height: 600
                },
                true
            ),
            Some(current)
        );
    }

    #[test]
    fn bounds_oversized_offscreen_geometry() {
        assert_eq!(
            fit_geometry(
                geometry(-500, -300, 2000, 1200),
                work_area(0, 0, 1280, 800),
                PhysicalSize {
                    width: 760,
                    height: 600
                },
                true,
            ),
            Some(geometry(0, 0, 1280, 800))
        );
    }

    #[test]
    fn lowers_minimum_when_display_is_smaller() {
        assert_eq!(
            fit_geometry(
                geometry(100, 100, 1280, 800),
                work_area(0, 0, 500, 400),
                PhysicalSize {
                    width: 760,
                    height: 600
                },
                true,
            ),
            Some(geometry(0, 0, 500, 400))
        );
    }

    #[test]
    fn keeps_negative_monitor_origins() {
        assert_eq!(
            fit_geometry(
                geometry(0, 0, 800, 600),
                work_area(-1920, -100, 1920, 1080),
                PhysicalSize {
                    width: 760,
                    height: 600
                },
                true,
            ),
            Some(geometry(-800, 0, 800, 600))
        );
    }

    #[test]
    fn converts_logical_minimum_to_bounded_physical_pixels() {
        assert_eq!(
            physical_minimum(
                Some(760.0),
                Some(600.0),
                1.5,
                PhysicalSize {
                    width: 1000,
                    height: 700
                },
            )
            .unwrap(),
            Some(PhysicalSize {
                width: 1000,
                height: 700
            })
        );
        assert_eq!(
            fit_geometry(
                geometry(0, 0, 800, 650),
                work_area(0, 0, 1600, 1000),
                PhysicalSize {
                    width: 1140,
                    height: 900
                },
                true,
            ),
            Some(geometry(0, 0, 1140, 900))
        );
    }

    fn monitor_key(area: WorkArea) -> MonitorKey {
        MonitorKey {
            work_area: area,
            scale_factor: 1.0_f64.to_bits(),
        }
    }

    fn minimum() -> PhysicalSize<u32> {
        PhysicalSize {
            width: 760,
            height: 600,
        }
    }

    fn is_visible(geometry: Geometry, areas: &[WorkArea]) -> bool {
        areas.iter().any(|area| {
            rectangles_intersect(geometry.position, geometry.size, area.position, area.size)
        })
    }

    #[test]
    fn resize_drag_across_two_monitors_does_not_move_window() {
        let left = work_area(0, 0, 1920, 1080);
        let right = work_area(1920, 0, 1920, 1080);
        let areas = [left, right];
        let dragged = geometry(1400, 100, 1000, 700);
        assert!(is_visible(dragged, &areas));

        let (should_apply, clamp_position) = correction(
            Trigger::Resized,
            Some(monitor_key(left)),
            monitor_key(left),
            is_visible(dragged, &areas),
        );
        assert!(should_apply);
        assert!(!clamp_position);
        assert_eq!(
            fit_geometry(dragged, left, minimum(), clamp_position),
            Some(dragged)
        );
    }

    #[test]
    fn resize_that_leaves_every_work_area_moves_window_inside() {
        let area = work_area(0, 0, 1920, 1080);
        let stranded = geometry(-2000, 100, 800, 600);
        let visible = is_visible(stranded, &[area]);
        assert!(!visible);

        let (should_apply, clamp_position) = correction(
            Trigger::Resized,
            Some(monitor_key(area)),
            monitor_key(area),
            visible,
        );
        assert!(should_apply);
        assert!(clamp_position);
        assert_eq!(
            fit_geometry(stranded, area, minimum(), clamp_position),
            Some(geometry(0, 100, 800, 600))
        );
    }

    #[test]
    fn resize_clamps_size_without_moving_partly_visible_window() {
        let area = work_area(0, 0, 1280, 800);
        let oversized = geometry(-300, 50, 2000, 1200);
        let visible = is_visible(oversized, &[area]);
        assert!(visible);

        let (_, clamp_position) = correction(
            Trigger::Resized,
            Some(monitor_key(area)),
            monitor_key(area),
            visible,
        );
        assert_eq!(
            fit_geometry(oversized, area, minimum(), clamp_position),
            Some(geometry(-300, 50, 1280, 800))
        );
    }

    #[test]
    fn startup_restore_clamps_offscreen_geometry() {
        assert_eq!(
            fit_geometry(
                geometry(5000, 4000, 800, 600),
                work_area(0, 0, 1920, 1080),
                minimum(),
                true,
            ),
            Some(geometry(1120, 480, 800, 600))
        );
    }
}
