//! 触屏的双指手势：两根手指按下后拖动是平移画布，张开、捏合是缩放。
//! 一根手指和触控笔由系统转成鼠标，跟鼠标一样用当前工具；这里只管第二根手指按下之后的事。
//! 窗口这一层把触屏的每个触点交给 Touches，它算出手势交给画布。

use crate::whiteboard::core::model::{Vec2, vec2};

/// 两指间距小于这个值（逻辑像素）时按这个值算，手指几乎重合时缩放比例不会乱跳
const MIN_SPREAD: f32 = 24.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TouchGesture {
    /// 第二根手指按下：第一根手指开始的画线、拖动要撤销
    Begin,
    /// center 是两指中点（窗口里的逻辑像素），pan 是中点这一下挪了多少，scale 是两指间距变成了原来的几倍
    Move { center: Vec2, pan: Vec2, scale: f32 },
    /// 手指全部抬起
    End,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    Down,
    Move,
    Up,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Span {
    center: Vec2,
    spread: f32,
}

#[derive(Default)]
pub struct Touches {
    contacts: Vec<(u32, Vec2)>,
    /// 正在做双指手势：从第二根手指按下到全部抬起
    gesture: bool,
    last: Option<Span>,
}

impl Touches {
    /// 处理触点 id 的一次按下、移动或抬起（at 是窗口里的逻辑像素）。
    /// 返回这条消息要不要拦下（不再交给系统转成鼠标），以及算出的手势。
    pub fn handle(&mut self, phase: Phase, id: u32, at: Vec2) -> (bool, Option<TouchGesture>) {
        match phase {
            Phase::Down => {
                self.contacts.retain(|(contact, _)| *contact != id);
                self.contacts.push((id, at));
                if self.contacts.len() < 2 {
                    return (self.gesture, None);
                }
                // 第三根手指按下时换一对手指量，不能让画面跳一下
                self.last = self.span();
                if self.gesture {
                    return (true, None);
                }
                self.gesture = true;
                (true, Some(TouchGesture::Begin))
            }
            Phase::Move => {
                if let Some(contact) = self.contacts.iter_mut().find(|(contact, _)| *contact == id) {
                    contact.1 = at;
                }
                if !self.gesture {
                    return (false, None);
                }
                let now = self.span();
                let gesture = match (self.last, now) {
                    (Some(last), Some(now)) => Some(TouchGesture::Move {
                        center: now.center,
                        pan: now.center - last.center,
                        scale: now.spread / last.spread,
                    }),
                    _ => None,
                };
                self.last = now;
                (true, gesture)
            }
            Phase::Up => {
                self.contacts.retain(|(contact, _)| *contact != id);
                if !self.gesture {
                    return (false, None);
                }
                if self.contacts.is_empty() {
                    self.gesture = false;
                    self.last = None;
                    return (true, Some(TouchGesture::End));
                }
                // 只剩一根手指时不再平移缩放，等它也抬起
                self.last = self.span();
                (true, None)
            }
        }
    }

    /// 系统把触点收回去了（比如弹出了别的窗口）：手势中断。
    pub fn reset(&mut self) -> Option<TouchGesture> {
        self.contacts.clear();
        self.last = None;
        std::mem::take(&mut self.gesture).then_some(TouchGesture::End)
    }

    #[cfg(test)]
    pub fn gesturing(&self) -> bool {
        self.gesture
    }

    fn span(&self) -> Option<Span> {
        let [(_, a), (_, b), ..] = self.contacts.as_slice() else {
            return None;
        };
        Some(Span {
            center: vec2((a.x + b.x) / 2., (a.y + b.y) / 2.),
            spread: (*a - *b).length().max(MIN_SPREAD),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_finger_is_left_to_the_system() {
        let mut touches = Touches::default();
        assert_eq!(touches.handle(Phase::Down, 1, vec2(10., 10.)), (false, None));
        assert_eq!(touches.handle(Phase::Move, 1, vec2(30., 10.)), (false, None));
        assert_eq!(touches.handle(Phase::Up, 1, vec2(30., 10.)), (false, None));
    }

    #[test]
    fn two_fingers_pan_and_zoom_until_both_lift() {
        let mut touches = Touches::default();
        touches.handle(Phase::Down, 1, vec2(100., 100.));
        assert_eq!(touches.handle(Phase::Down, 2, vec2(200., 100.)), (true, Some(TouchGesture::Begin)));
        // 两指一起往右挪 10：系统一次报一根手指，先动的那根让间距变小，后动的又变回来
        let (_, first) = touches.handle(Phase::Move, 1, vec2(110., 100.));
        let (swallowed, second) = touches.handle(Phase::Move, 2, vec2(210., 100.));
        assert!(swallowed);
        let (Some(TouchGesture::Move { pan: pan1, scale: scale1, .. }), Some(TouchGesture::Move { center, pan: pan2, scale: scale2 })) = (first, second) else {
            panic!("{first:?} {second:?}")
        };
        assert_eq!((center, pan1 + pan2), (vec2(160., 100.), vec2(10., 0.)));
        assert!((scale1 * scale2 - 1.).abs() < 1e-5);
        // 第二根手指再往外挪：间距变大是放大
        let (_, gesture) = touches.handle(Phase::Move, 2, vec2(310., 100.));
        let Some(TouchGesture::Move { scale, .. }) = gesture else { panic!("{gesture:?}") };
        assert!(scale > 1.9 && scale < 2.1, "{scale}");
        // 抬起一根以后还拦着，不再平移缩放，全部抬起时结束
        assert_eq!(touches.handle(Phase::Up, 1, vec2(110., 100.)), (true, None));
        assert_eq!(touches.handle(Phase::Move, 2, vec2(400., 100.)), (true, None));
        assert_eq!(touches.handle(Phase::Up, 2, vec2(400., 100.)), (true, Some(TouchGesture::End)));
        assert!(!touches.gesturing());
        assert_eq!(touches.handle(Phase::Down, 3, vec2(0., 0.)), (false, None));
    }

    #[test]
    fn a_third_finger_does_not_make_the_view_jump() {
        let mut touches = Touches::default();
        touches.handle(Phase::Down, 1, vec2(0., 0.));
        touches.handle(Phase::Down, 2, vec2(100., 0.));
        assert_eq!(touches.handle(Phase::Down, 3, vec2(500., 500.)), (true, None));
        // 量的还是前两根，没动就没有变化
        let (_, gesture) = touches.handle(Phase::Move, 3, vec2(510., 500.));
        assert_eq!(gesture, Some(TouchGesture::Move { center: vec2(50., 0.), pan: vec2(0., 0.), scale: 1. }));
        assert_eq!(touches.reset(), Some(TouchGesture::End));
        assert_eq!(touches.reset(), None);
    }
}
