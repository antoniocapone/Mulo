//! Talking to workers. For now the only one is this machine.

pub mod protocol;

/// The public key of a node. It is also its name: nobody can pretend to have
/// this name without the secret key that goes with it.
pub type NodeId = iroh::PublicKey;
