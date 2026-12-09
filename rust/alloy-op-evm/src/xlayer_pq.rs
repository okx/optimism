//! `XLayer` post-quantum (`XLayerPq`) hardfork.
//!
//! `XLayerPq` is an `XLayer`-only hardfork, scheduled by a timestamp in the chain config
//! (`xlayerPqTime` in the genesis, `xlayer_pq_time` in the rollup config) independently of the
//! [`OpSpecId`] sequence. Once active it adds the
//! [SLH-DSA-SHA2-128s precompile](crate::xlayer_slh_dsa) to the precompile set of every spec.
//!
//! Every EVM factory that executes `XLayer` blocks (op-reth, the kona executor, the FPVM and
//! zkVM proof clients) takes its precompile set from [`xlayer_pq_precompiles`] while the hardfork
//! is active, so they all agree on the precompiles and their warm addresses.

use crate::xlayer_slh_dsa::SLH_DSA_SHA2_128S;
use op_revm::{OpSpecId, precompiles::OpPrecompiles};
use revm::{precompile::Precompiles, primitives::OnceLock};

/// Returns whether the `XLayerPq` hardfork scheduled at `xlayer_pq_time` is active at
/// `timestamp`. An unscheduled hardfork (`None`) is never active.
pub const fn is_xlayer_pq_active(xlayer_pq_time: Option<u64>, timestamp: u64) -> bool {
    match xlayer_pq_time {
        Some(time) => timestamp >= time,
        None => false,
    }
}

/// Returns the precompile set for `spec` with the `XLayerPq` hardfork active: the OP precompiles
/// of `spec` plus [`SLH_DSA_SHA2_128S`].
pub fn xlayer_pq_precompiles(spec: OpSpecId) -> &'static Precompiles {
    macro_rules! cached {
        ($spec:expr) => {{
            static INSTANCE: OnceLock<Precompiles> = OnceLock::new();
            INSTANCE.get_or_init(|| {
                let mut precompiles = OpPrecompiles::new_with_spec($spec).precompiles().clone();
                precompiles.extend([SLH_DSA_SHA2_128S]);
                precompiles
            })
        }};
    }

    // Exhaustive so a new `OpSpecId` cannot silently miss the `XLayerPq` precompiles.
    match spec {
        OpSpecId::BEDROCK => cached!(OpSpecId::BEDROCK),
        OpSpecId::REGOLITH => cached!(OpSpecId::REGOLITH),
        OpSpecId::CANYON => cached!(OpSpecId::CANYON),
        OpSpecId::ECOTONE => cached!(OpSpecId::ECOTONE),
        OpSpecId::FJORD => cached!(OpSpecId::FJORD),
        OpSpecId::GRANITE => cached!(OpSpecId::GRANITE),
        OpSpecId::HOLOCENE => cached!(OpSpecId::HOLOCENE),
        OpSpecId::ISTHMUS => cached!(OpSpecId::ISTHMUS),
        OpSpecId::JOVIAN => cached!(OpSpecId::JOVIAN),
        OpSpecId::KARST => cached!(OpSpecId::KARST),
        OpSpecId::INTEROP => cached!(OpSpecId::INTEROP),
    }
}

/// An EVM factory whose precompile set follows the `XLayerPq` hardfork.
///
/// Block executors set the activation time from the chain config they execute under (see
/// [`OpHardforks::xlayer_pq_activation`](alloy_op_hardforks::OpHardforks::xlayer_pq_activation)).
/// Factories default to an unscheduled hardfork.
pub trait XLayerPqEvmFactory {
    /// Sets the `XLayerPq` activation timestamp; `None` leaves the hardfork unscheduled.
    fn set_xlayer_pq_time(&mut self, xlayer_pq_time: Option<u64>);

    /// Returns the `XLayerPq` activation timestamp, if scheduled.
    fn xlayer_pq_time(&self) -> Option<u64>;
}
