use super::{InventoryError, InventoryInput, InventoryState, Regime};
use crate::MonotonicNanos;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AnalyticsError {
    ClockRegression,
    UnavailableSample,
    MissingFillSamples,
    Restatement,
    Overflow,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InventoryMetrics {
    pub peak_absolute_atoms: u128,
    pub outside_neutral_ns: u64,
    pub critical_ns: u64,
    /// Integral of absolute filled position, quantity atoms × nanoseconds.
    pub absolute_atom_ns: u128,
    pub turnover_atoms: u128,
    /// Includes the opening leg of a flip.
    pub accumulated_atoms: u128,
    /// Includes the closing leg of a flip.
    pub reduced_atoms: u128,
    /// Time since filled inventory last opened or changed sign.
    pub directional_age_ns: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Sample {
    time: MonotonicNanos,
    position: i128,
    outside_neutral: bool,
    critical: bool,
    fills: u64,
    restatements: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InventoryAnalytics {
    last: Option<Sample>,
    metrics: InventoryMetrics,
    fault: Option<AnalyticsError>,
}

impl InventoryAnalytics {
    pub fn metrics(&self) -> Result<InventoryMetrics, AnalyticsError> {
        self.fault.map_or(Ok(self.metrics), Err)
    }

    /// Updates diagnostics from one inventory observation. A failed segment
    /// remains unavailable until replaced by a fresh accumulator.
    pub fn observe(
        &mut self,
        now: MonotonicNanos,
        state: Result<InventoryState, InventoryError>,
        input: InventoryInput,
    ) {
        if self.fault.is_none() {
            self.fault = self.update(now, state, input).err();
        }
    }

    fn update(
        &mut self,
        time: MonotonicNanos,
        state: Result<InventoryState, InventoryError>,
        input: InventoryInput,
    ) -> Result<(), AnalyticsError> {
        use AnalyticsError as E;
        let state = state.map_err(|error| match error {
            InventoryError::ClockRegression => E::ClockRegression,
            _ => E::UnavailableSample,
        })?;
        let current = Sample {
            time,
            position: state.actual.atoms(),
            outside_neutral: state.outside_neutral,
            critical: state.projected_regime.buy.max(state.projected_regime.sell)
                >= Regime::Critical,
            fills: input.fills,
            restatements: input.restatements,
        };
        let mut next = self.metrics;
        let magnitude = current.position.unsigned_abs();
        next.peak_absolute_atoms = next.peak_absolute_atoms.max(magnitude);
        if let Some(last) = self.last {
            if current.restatements != last.restatements {
                return Err(E::Restatement);
            }
            let delta = current.fills.checked_sub(last.fills);
            if delta != Some(1) && !(delta == Some(0) && current.position == last.position) {
                return Err(E::MissingFillSamples);
            }
            let elapsed = time
                .get()
                .checked_sub(last.time.get())
                .ok_or(E::ClockRegression)?;
            if last.outside_neutral {
                next.outside_neutral_ns = next
                    .outside_neutral_ns
                    .checked_add(elapsed)
                    .ok_or(E::Overflow)?;
            }
            if last.critical {
                next.critical_ns = next.critical_ns.checked_add(elapsed).ok_or(E::Overflow)?;
            }
            let previous = last.position.unsigned_abs();
            let area = previous
                .checked_mul(u128::from(elapsed))
                .ok_or(E::Overflow)?;
            next.absolute_atom_ns = next.absolute_atom_ns.checked_add(area).ok_or(E::Overflow)?;
            let turnover = last.position.abs_diff(current.position);
            next.turnover_atoms = next
                .turnover_atoms
                .checked_add(turnover)
                .ok_or(E::Overflow)?;
            let same_direction = last.position.signum() == current.position.signum();
            let (reduced, accumulated) = if same_direction {
                (
                    previous.saturating_sub(magnitude),
                    magnitude.saturating_sub(previous),
                )
            } else {
                (previous, magnitude)
            };
            next.reduced_atoms = next.reduced_atoms.checked_add(reduced).ok_or(E::Overflow)?;
            next.accumulated_atoms = next
                .accumulated_atoms
                .checked_add(accumulated)
                .ok_or(E::Overflow)?;
            next.directional_age_ns = if same_direction && current.position != 0 {
                next.directional_age_ns
                    .checked_add(elapsed)
                    .ok_or(E::Overflow)?
            } else {
                0
            };
        }
        self.metrics = next;
        self.last = Some(current);
        Ok(())
    }
}
