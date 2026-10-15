use super::{
    CachedChartPreview, CachedImage, ChartPreviewKey, ChartPreviwState, ClipboardImageData,
    DatasetPlotingData, ImageLoadKey, ImgState, PreviewChartViewport,
};

impl ImgState {
    pub fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.protocol = None;
        self.clipboard_image = None;
        self.ds = None;
        self.current_key = None;
        self.window = None;
        self.error = None;
        self.cached_images.clear();
        self.failed_images.clear();
        self.pending_keys.clear();
    }

    pub fn cached_failure(&self, key: &ImageLoadKey) -> Option<&str> {
        self.failed_images
            .iter()
            .find(|(failed_key, _)| failed_key == key)
            .map(|(_, message)| message.as_str())
    }

    pub fn cache_failure(&mut self, key: ImageLoadKey, message: String) {
        if key.generation != self.generation {
            return;
        }
        self.pending_keys.remove(&key);
        self.cached_images.retain(|entry| entry.key != key);
        self.failed_images
            .retain(|(failed_key, _)| failed_key != &key);
        self.failed_images.push_back((key.clone(), message.clone()));
        while self.failed_images.len() > 12 {
            self.failed_images.pop_front();
        }
        if self.current_key.as_ref() == Some(&key) {
            self.protocol = None;
            self.clipboard_image = None;
            self.error = Some(message);
        }
    }

    pub fn current_request_key(&self) -> Option<ImageLoadKey> {
        self.current_key.clone()
    }

    pub fn has_cached_image(&self, key: &ImageLoadKey) -> bool {
        self.cached_images.iter().any(|entry| &entry.key == key)
    }

    pub fn touch_cached_image(&mut self, key: &ImageLoadKey) -> Option<ClipboardImageData> {
        let index = self
            .cached_images
            .iter()
            .position(|entry| &entry.key == key)?;
        let entry = self.cached_images.remove(index)?;
        let clipboard_image = entry.clipboard_image.clone();
        self.cached_images.push_back(entry);
        Some(clipboard_image)
    }

    pub fn cache_image(
        &mut self,
        key: ImageLoadKey,
        clipboard_image: ClipboardImageData,
        capacity: usize,
    ) {
        if key.generation != self.generation {
            return;
        }
        self.failed_images
            .retain(|(failed_key, _)| failed_key != &key);
        self.cached_images.retain(|entry| entry.key != key);
        self.cached_images.push_back(CachedImage {
            key,
            clipboard_image,
        });
        while self.cached_images.len() > capacity {
            self.cached_images.pop_front();
        }
    }

    pub fn begin_loading(&mut self, key: ImageLoadKey, idx_loaded: i32) {
        self.protocol = None;
        self.clipboard_image = None;
        self.error = None;
        self.ds = Some(key.ds_path.clone());
        self.current_key = Some(key.clone());
        self.idx_loaded = idx_loaded;
        self.pending_keys.insert(key);
    }
}

impl ChartPreviwState {
    pub fn current_request_key(&self) -> Option<ChartPreviewKey> {
        let (width, height) = self.rendered_size?;
        let key = ChartPreviewKey {
            ds_path: self.ds_loaded.clone()?,
            selection: self.ds_selection.clone()?,
            mode: self.rendered_mode?,
            x_axis_scale: self.x_axis_scale,
            y_axis_scale: self.y_axis_scale,
            viewport: self.rendered_viewport,
            roi: self.rendered_roi,
            histogram_selection: self.histogram_selection,
            histogram_range: self.histogram_range,
            width,
            height,
        };
        key.has_viable_render_size().then_some(key)
    }

    pub fn touch_cached_preview(
        &mut self,
        key: &ChartPreviewKey,
    ) -> Option<(ClipboardImageData, PreviewChartViewport, DatasetPlotingData)> {
        if !key.has_viable_render_size() {
            return None;
        }
        let index = self
            .cached_previews
            .iter()
            .position(|entry| &entry.key == key)?;
        let entry = self.cached_previews.remove(index)?;
        let clipboard_image = entry.clipboard_image.clone();
        let data_bounds = entry.data_bounds;
        let data_preview = entry.data_preview.clone();
        self.cached_previews.push_back(entry);
        Some((clipboard_image, data_bounds, data_preview))
    }

    pub fn cache_preview(
        &mut self,
        key: ChartPreviewKey,
        clipboard_image: ClipboardImageData,
        data_bounds: PreviewChartViewport,
        data_preview: DatasetPlotingData,
        capacity: usize,
    ) {
        if !key.has_viable_render_size() {
            return;
        }
        self.cached_previews.retain(|entry| entry.key != key);
        self.cached_previews.push_back(CachedChartPreview {
            key,
            clipboard_image,
            data_bounds,
            data_preview,
        });
        while self.cached_previews.len() > capacity {
            self.cached_previews.pop_front();
        }
    }

    pub fn begin_loading(&mut self, key: ChartPreviewKey) {
        self.ds_loaded = Some(key.ds_path.clone());
        self.ds_selection = Some(key.selection.clone());
        self.rendered_mode = Some(key.mode);
        self.rendered_viewport = key.viewport;
        self.rendered_roi = key.roi;
        self.rendered_size = Some((key.width, key.height));
        self.error = None;
        self.current_data = None;
        self.pending_key = Some(key);
    }

    pub fn clear_rendered_preview(&mut self) {
        self.ds_loaded = None;
        self.ds_selection = None;
        self.rendered_mode = None;
        self.rendered_viewport = None;
        self.rendered_roi = None;
        self.rendered_size = None;
        self.protocol = None;
        self.clipboard_image = None;
        self.error = None;
        self.pending_key = None;
        self.last_plot_area = None;
        self.drag_state = None;
    }
}
