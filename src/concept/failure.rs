#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Invalid,
    NotFound,
    Conflict,
    IpPoolMissing,
    IpPoolExhausted,
    Draining,
    Storage,
}
