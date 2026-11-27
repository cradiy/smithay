use std::sync::{Arc, atomic::Ordering};

use portable_atomic::AtomicF64;
use tracing::{trace, trace_span, warn};
use wayland_protocols::xdg::xdg_output::zv1::server::{
    zxdg_output_manager_v1::{self, ZxdgOutputManagerV1},
    zxdg_output_v1::{self, ZxdgOutputV1},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, New, Resource,
    protocol::wl_output::{self, Mode as WMode, WlOutput},
};

use crate::wayland::{Dispatch2, GlobalData, GlobalDispatch2, compositor::CompositorHandler};

use super::{Output, OutputHandler, OutputUserData, WlOutputData, xdg::XdgOutput};

/*
 * Wl Output
 */

impl<D> GlobalDispatch2<WlOutput, D> for WlOutputData
where
    D: Dispatch<WlOutput, OutputUserData>,
    D: OutputHandler,
    D: CompositorHandler,
    D: 'static,
{
    fn bind(
        &self,
        state: &mut D,
        _dh: &DisplayHandle,
        client: &Client,
        resource: New<WlOutput>,
        data_init: &mut DataInit<'_, D>,
    ) {
        let client_scale = state.client_compositor_state(client).clone_client_scale();
        let handle = self.output.lock().unwrap().clone();
        let output = data_init.init(
            resource,
            OutputUserData {
                output: self.identity.clone(),
                active: self.active.clone(),
                last_client_scale: AtomicF64::new(client_scale.load(Ordering::Acquire)),
                client_scale,
            },
        );

        let Some(handle) = handle else {
            return;
        };
        let mut inner = handle.inner.0.lock().unwrap();

        let span = trace_span!("output_bind", name = inner.name);
        let _enter = span.enter();

        trace!("New WlOutput global instantiated");

        if inner.modes.is_empty() {
            warn!("Output is used with no modes set");
        }
        if inner.current_mode.is_none() {
            warn!("Output is used with no current mod set");
        }
        if inner.preferred_mode.is_none() {
            warn!("Output is used with not preferred mode set");
        }

        inner.send_geometry_to(&output);

        for &mode in &inner.modes {
            let mut flags = WMode::empty();
            if Some(mode) == inner.current_mode {
                flags |= WMode::Current;
            }
            if Some(mode) == inner.preferred_mode {
                flags |= WMode::Preferred;
            }
            output.mode(flags, mode.size.w, mode.size.h, mode.refresh);
        }

        if output.version() >= 4 {
            output.name(inner.name.clone());
            output.description(inner.description.clone())
        }

        if output.version() >= 2 {
            output.scale(inner.scale.integer_scale());
            output.done();
        }

        // Send enter for surfaces already on this output.
        for surface in &inner.surfaces {
            if let Ok(surface) = surface.upgrade() {
                if surface.client().as_ref() == Some(client) {
                    surface.enter(&output);
                }
            }
        }

        inner.instances.push(output.downgrade());

        drop(inner);
        state.output_bound(handle, output);
    }

    fn can_view(&self, client: &Client) -> bool {
        self.filter.as_ref().is_none_or(|filter| filter(client))
    }
}

impl<D> Dispatch2<WlOutput, D> for OutputUserData {
    fn request(
        &self,
        _state: &mut D,
        _client: &Client,
        _resource: &WlOutput,
        _request: wl_output::Request,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
    }

    fn destroyed(&self, _state: &mut D, _client_id: wayland_server::backend::ClientId, output: &WlOutput) {
        if let Some(o) = self.output.upgrade() {
            o.inner
                .0
                .lock()
                .unwrap()
                .instances
                .retain(|o| o.id() != output.id());
        }
    }
}

/*
 * XDG Output
 */

impl<D> GlobalDispatch2<ZxdgOutputManagerV1, D> for GlobalData
where
    D: Dispatch<ZxdgOutputManagerV1, GlobalData>,
    D: Dispatch<ZxdgOutputV1, XdgOutputUserData>,
    D: 'static,
{
    fn bind(
        &self,
        _state: &mut D,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZxdgOutputManagerV1>,
        data_init: &mut DataInit<'_, D>,
    ) {
        data_init.init(resource, GlobalData);
    }
}

impl<D> Dispatch2<ZxdgOutputManagerV1, D> for GlobalData
where
    D: Dispatch<ZxdgOutputV1, XdgOutputUserData>,
    D: CompositorHandler,
    D: 'static,
{
    fn request(
        &self,
        state: &mut D,
        client: &Client,
        _resource: &ZxdgOutputManagerV1,
        request: zxdg_output_manager_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        match request {
            zxdg_output_manager_v1::Request::GetXdgOutput {
                id,
                output: wl_output,
            } => {
                let client_scale = state.client_compositor_state(client).clone_client_scale();
                let Some(output) = Output::from_resource(&wl_output) else {
                    // A removed output can still be referenced by an in-flight request.
                    data_init.init(
                        id,
                        XdgOutputUserData {
                            xdg_output: None,
                            last_client_scale: AtomicF64::new(client_scale.load(Ordering::Acquire)),
                            client_scale,
                        },
                    );
                    return;
                };
                let mut inner = output.inner.0.lock().unwrap();

                if inner.xdg_output.is_none() {
                    inner.xdg_output = Some(XdgOutput::new(&inner));
                }
                let xdg_output = inner.xdg_output.as_ref().unwrap();

                let id = data_init.init(
                    id,
                    XdgOutputUserData {
                        xdg_output: Some(xdg_output.clone()),
                        last_client_scale: AtomicF64::new(client_scale.load(Ordering::Acquire)),
                        client_scale,
                    },
                );

                xdg_output.add_instance(&id, &wl_output);
            }
            zxdg_output_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

/// User data of Xdg Output
#[derive(Debug)]
pub struct XdgOutputUserData {
    xdg_output: Option<XdgOutput>,
    pub(super) last_client_scale: AtomicF64,
    pub(super) client_scale: Arc<AtomicF64>,
}

impl<D> Dispatch2<ZxdgOutputV1, D> for XdgOutputUserData {
    fn request(
        &self,
        _state: &mut D,
        _client: &Client,
        _resource: &ZxdgOutputV1,
        _request: zxdg_output_v1::Request,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
    }

    fn destroyed(
        &self,
        _state: &mut D,
        _client_id: wayland_server::backend::ClientId,
        xdg_output: &ZxdgOutputV1,
    ) {
        if let Some(output) = &self.xdg_output {
            output
                .inner
                .lock()
                .unwrap()
                .instances
                .retain(|o| o.id() != xdg_output.id());
        }
    }
}
