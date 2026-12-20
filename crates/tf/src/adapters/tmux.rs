/// `tmux`. run/* needs no calls yet; session methods are added later.
pub trait Tmux {}

pub struct RealTmux;

impl Tmux for RealTmux {}
