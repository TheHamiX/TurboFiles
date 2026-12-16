// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;

use libadwaita as adw;
use adw::prelude::*;
use adw::{gdk, glib, gtk};
use gtk::gdk_pixbuf;

const MAX_CACHE_ENTRIES: usize = 512;
const MAX_THUMB_FILE_BYTES: u64 = 35 * 1024 * 1024;
const WORKER_THREADS: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ThumbKey {
    pub path: PathBuf,
    pub size: i32,
    pub modified_ms: i64,
}

struct DecodedThumb {
    key: ThumbKey,
    width: i32,
    height: i32,
    rowstride: usize,
    has_alpha: bool,
    pixels: Vec<u8>,
}

struct ThumbJob {
    key: ThumbKey,
}

struct State {
    cache: HashMap<ThumbKey, gdk::Texture>,
    order: VecDeque<ThumbKey>,
    in_flight: HashSet<ThumbKey>,
    failed: HashSet<ThumbKey>,
    waiters: HashMap<ThumbKey, Vec<(glib::WeakRef<gtk::Image>, PathBuf, i32)>>,
    polling: bool,
}

#[derive(Clone)]
pub struct ThumbCache {
    state: Rc<RefCell<State>>,
    queue: Arc<(Mutex<VecDeque<ThumbJob>>, Condvar)>,
    rx: Rc<RefCell<mpsc::Receiver<DecodedThumb>>>,
}

impl ThumbCache {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<DecodedThumb>();
        let queue: Arc<(Mutex<VecDeque<ThumbJob>>, Condvar)> =
            Arc::new((Mutex::new(VecDeque::new()), Condvar::new()));

        for _ in 0..WORKER_THREADS {
            let q = queue.clone();
            let tx_w = tx.clone();
            std::thread::spawn(move || {
                loop {
                    let job = {
                        let (lock, cvar) = &*q;
                        let mut guard = lock.lock().unwrap();
                        while guard.is_empty() {
                            guard = cvar.wait(guard).unwrap();
                        }
                        // Pop newest jobs first (LIFO) so items currently scrolled into view load immediately.
                        guard.pop_back()
                    };
                    let Some(job) = job else { continue };
                    let decoded = decode_image(&job.key);
                    let _ = tx_w.send(decoded);
                }
            });
        }

        Self {
            state: Rc::new(RefCell::new(State {
                cache: HashMap::new(),
                order: VecDeque::new(),
                in_flight: HashSet::new(),
                failed: HashSet::new(),
                waiters: HashMap::new(),
                polling: false,
            })),
            queue,
            rx: Rc::new(RefCell::new(rx)),
        }
    }

    pub fn bind_image(&self, image: &gtk::Image, path: PathBuf, modified_ms: i64, size: i32, fallback_icon: &str) {
        let key = ThumbKey {
            path: path.clone(),
            size,
            modified_ms,
        };

        // Tag the widget so async callbacks never overwrite a recycled ListItem.
        unsafe {
            image.set_data("rusfiles-thumb-path", (path.clone(), size));
        }

        {
            let st = self.state.borrow();
            if let Some(tex) = st.cache.get(&key) {
                image.set_paintable(Some(tex));
                image.add_css_class("thumb-image");
                return;
            }
            if st.failed.contains(&key) {
                image.set_icon_name(Some(fallback_icon));
                image.remove_css_class("thumb-image");
                return;
            }
        }

        image.set_icon_name(Some(fallback_icon));
        image.remove_css_class("thumb-image");

        let need_enqueue;
        {
            let mut st = self.state.borrow_mut();
            st.waiters
                .entry(key.clone())
                .or_default()
                .push((image.downgrade(), path, size));
            need_enqueue = !st.in_flight.contains(&key);
            if need_enqueue {
                st.in_flight.insert(key.clone());
            }
        }

        if need_enqueue {
            let (lock, cvar) = &*self.queue;
            let mut q = lock.lock().unwrap();
            if q.len() > 256 {
                q.pop_front();
            }
            q.push_back(ThumbJob { key });
            cvar.notify_one();
            drop(q);
            self.ensure_polling();
        }
    }

    fn ensure_polling(&self) {
        {
            let mut st = self.state.borrow_mut();
            if st.polling {
                return;
            }
            st.polling = true;
        }
        let cache = self.clone();
        glib::timeout_add_local(Duration::from_millis(20), move || {
            let mut drained = Vec::new();
            {
                let rx = cache.rx.borrow();
                while let Ok(msg) = rx.try_recv() {
                    drained.push(msg);
                }
            }

            let mut st = cache.state.borrow_mut();
            for item in drained {
                st.in_flight.remove(&item.key);
                let waiters = st.waiters.remove(&item.key).unwrap_or_default();
                if item.pixels.is_empty() || item.width <= 0 || item.height <= 0 {
                    st.failed.insert(item.key);
                    continue;
                }
                let format = if item.has_alpha {
                    gdk::MemoryFormat::R8g8b8a8
                } else {
                    gdk::MemoryFormat::R8g8b8
                };
                let bytes = glib::Bytes::from_owned(item.pixels);
                let tex: gdk::Texture = gdk::MemoryTexture::new(
                    item.width,
                    item.height,
                    format,
                    &bytes,
                    item.rowstride,
                )
                .upcast();

                if st.cache.len() >= MAX_CACHE_ENTRIES
                    && let Some(oldest) = st.order.pop_front()
                {
                    st.cache.remove(&oldest);
                }
                st.order.push_back(item.key.clone());
                st.cache.insert(item.key, tex.clone());

                for (weak_img, expected_path, expected_size) in waiters {
                    if let Some(img) = weak_img.upgrade() {
                        let matches = unsafe {
                            img.data::<(PathBuf, i32)>("rusfiles-thumb-path")
                                .is_some_and(|ptr| {
                                    let r = ptr.as_ref();
                                    r.0 == expected_path && r.1 == expected_size
                                })
                        };
                        if matches {
                            img.set_paintable(Some(&tex));
                            img.add_css_class("thumb-image");
                        }
                    }
                }
            }

            if st.in_flight.is_empty() {
                st.polling = false;
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }
}

fn decode_image(key: &ThumbKey) -> DecodedThumb {
    let empty = || DecodedThumb {
        key: key.clone(),
        width: 0,
        height: 0,
        rowstride: 0,
        has_alpha: false,
        pixels: Vec::new(),
    };
    let Ok(meta) = std::fs::metadata(&key.path) else {
        return empty();
    };
    if meta.len() > MAX_THUMB_FILE_BYTES {
        return empty();
    }
    let Ok(pixbuf) = gdk_pixbuf::Pixbuf::from_file_at_scale(&key.path, key.size, key.size, true) else {
        return empty();
    };
    let width = pixbuf.width();
    let height = pixbuf.height();
    let rowstride = pixbuf.rowstride() as usize;
    let has_alpha = pixbuf.has_alpha();
    let pixels = pixbuf.read_pixel_bytes().to_vec();
    DecodedThumb {
        key: key.clone(),
        width,
        height,
        rowstride,
        has_alpha,
        pixels,
    }
}
