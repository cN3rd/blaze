// Own program f3-dyn (front2), on the real libraries, so `Box` and the unsizing lang items come
// from them: a call through `&dyn Area`, a call through `Box<dyn Area>` and that box's drop
// through the vtable's drop word. No formatting: the lines are chosen and written as bytes. The
// boxes are std's, so the free goes through the vtable's size and alignment to the global heap.
use std::io::Write;

trait Area {
    fn area(&self) -> u32;
}

struct Square(u32);

struct Counted<'a> {
    side: u32,
    drops: &'a mut u32,
}

impl Area for Square {
    fn area(&self) -> u32 {
        self.0 * self.0
    }
}

impl Area for Counted<'_> {
    fn area(&self) -> u32 {
        self.side * 2
    }
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        *self.drops += 1;
    }
}

fn through_ref(a: &dyn Area) -> u32 {
    a.area()
}

fn main() -> std::io::Result<()> {
    let mut out = std::io::stdout();
    let mut drops = 0;
    let square = Square(5);
    // 25 + 2 * 3 + 2 * 4 + 3 = 42 when every call goes to its own impl.
    let mut total = through_ref(&square);
    {
        let first: Box<dyn Area + '_> = Box::new(Counted { side: 3, drops: &mut drops });
        total += first.area();
    }
    {
        let second: Box<dyn Area + '_> = Box::new(Counted { side: 4, drops: &mut drops });
        total += through_ref(&*second) + 3;
    }
    if total == 42 {
        out.write_all(b"dyn: 42\n")?;
    } else {
        out.write_all(b"dyn: wrong total\n")?;
    }
    if drops == 2 {
        out.write_all(b"dropped: 2\n")?;
    } else {
        out.write_all(b"dropped: wrong count\n")?;
    }
    Ok(())
}
