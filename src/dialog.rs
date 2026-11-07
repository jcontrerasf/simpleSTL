//! Diálogos de archivos sin bloquear la ventana.
//!
//! `rfd::FileDialog` es síncrono: llamado desde el render loop detiene el procesamiento de
//! eventos y el compositor, al no recibir respuesta a sus pings, marca la app como "no
//! responde". Aquí el diálogo corre en otro hilo; al cerrarse envía las rutas por un canal y
//! despierta el loop (que puede estar en `ControlFlow::Wait`) con un evento de usuario.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use winit::event_loop::EventLoopProxy;

/// Un diálogo a la vez. `P` es lo que se hará con las rutas elegidas (y los datos que
/// necesita, capturados al abrirlo).
pub struct Dialogs<P> {
    proxy: EventLoopProxy<()>,
    pending: Option<(P, Receiver<Vec<PathBuf>>)>,
}

impl<P> Dialogs<P> {
    pub fn new(proxy: EventLoopProxy<()>) -> Self {
        Self { proxy, pending: None }
    }

    pub fn is_open(&self) -> bool {
        self.pending.is_some()
    }

    /// Abre el diálogo que construye `show` (devuelve las rutas elegidas; vacío si se
    /// cancela). Si ya hay uno abierto no hace nada.
    pub fn open(&mut self, purpose: P, show: impl FnOnce() -> Vec<PathBuf> + Send + 'static) {
        if self.is_open() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let _ = tx.send(show());
            let _ = proxy.send_event(());
        });
        self.pending = Some((purpose, rx));
    }

    /// El diálogo recién cerrado, con las rutas elegidas (vacío si se canceló).
    pub fn poll(&mut self) -> Option<(P, Vec<PathBuf>)> {
        let (_, rx) = self.pending.as_ref()?;
        let paths = match rx.try_recv() {
            Ok(paths) => paths,
            Err(TryRecvError::Empty) => return None,
            // El hilo del diálogo murió sin responder: se trata como cancelado.
            Err(TryRecvError::Disconnected) => Vec::new(),
        };
        let (purpose, _) = self.pending.take()?;
        Some((purpose, paths))
    }
}
