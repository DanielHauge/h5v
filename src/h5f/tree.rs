use std::{cell::RefCell, fs, path::Path, rc::Rc};

use hdf5_metno::{
    plist::file_access::FileCloseDegree,
    sync::sync,
    types::{IntSize, TypeDescriptor, VarLenUnicode},
    Dataset, File, Group, LinkType, LocationType, OpenMode,
};
use hdf5_metno_sys::h5t::{H5T_class_t::H5T_COMPOUND, H5Tget_class};
use ratatui::style::Color;
use tempfile::NamedTempFile;

use crate::{
    h5f::read_string_attr_values,
    ui::render::{
        encoding_from_dtype, is_image, is_type_matrixable, sprint_typedescriptor, MatrixRenderType,
    },
};

use super::{
    attrs::HasName,
    compound::root_compound_projection,
    meta::{CompoundFieldProjection, DatasetMeta, EnumRenderOverrides, GroupMeta, ImageType},
    model::{DatasetHandle, DatasetIdentity, DatasetMetaState, H5FNode, Node, H5F},
    ReadOpenMode, RequestedOpenMode, ResolvedOpenMode,
};

fn highlight_hint_from_name(name: &str) -> Option<String> {
    name.rsplit_once('.')
        .map(|(_, ext)| ext.trim())
        .filter(|ext| !ext.is_empty())
        .map(|ext| ext.to_ascii_lowercase())
}

fn resolve_highlight_hint(attr_hint: Option<String>, dataset_name: &str) -> Option<String> {
    attr_hint
        .map(|hint| hint.trim().to_ascii_lowercase())
        .filter(|hint| !hint.is_empty())
        .or_else(|| highlight_hint_from_name(dataset_name))
}

const ENUM_SYMBOLS_ATTR: &str = "SYMBOLS";
const ENUM_COLORS_ATTR: &str = "COLORS";

fn sanitize_attr_name_segment(segment: &str) -> Option<String> {
    let mut out = String::new();
    let mut last_was_separator = false;
    for ch in segment.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_uppercase());
            last_was_separator = false;
        } else if !last_was_separator {
            out.push('_');
            last_was_separator = true;
        }
    }

    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn enum_render_attr_names(
    base_name: &str,
    compound_projection: Option<&CompoundFieldProjection>,
) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(prefix) = compound_projection.and_then(|projection| {
        projection
            .field_path
            .iter()
            .filter_map(|segment| sanitize_attr_name_segment(&segment.name))
            .reduce(|acc, item| format!("{acc}_{item}"))
    }) {
        names.push(format!("{prefix}_{base_name}"));
    }
    names.push(base_name.to_string());
    names
}

fn read_named_string_attr_values(dataset: &Dataset, attr_names: &[String]) -> Option<Vec<String>> {
    attr_names.iter().find_map(|attr_name| {
        dataset
            .attr(attr_name)
            .ok()
            .and_then(|attr| read_string_attr_values(&attr).ok())
    })
}

fn parse_enum_color(value: &str) -> Option<Color> {
    crate::configure::parse_color(value)
}

fn resolve_enum_render_overrides(
    dataset: &Dataset,
    compound_projection: Option<&CompoundFieldProjection>,
    type_descriptor: &TypeDescriptor,
) -> Option<EnumRenderOverrides> {
    if !matches!(type_descriptor, TypeDescriptor::Enum(_)) {
        return None;
    }

    let symbols = read_named_string_attr_values(
        dataset,
        &enum_render_attr_names(ENUM_SYMBOLS_ATTR, compound_projection),
    )
    .map(|values| {
        values
            .into_iter()
            .map(|value| {
                let trimmed = value.trim().to_string();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                }
            })
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();

    let colors = read_named_string_attr_values(
        dataset,
        &enum_render_attr_names(ENUM_COLORS_ATTR, compound_projection),
    )
    .map(|values| {
        values
            .into_iter()
            .map(|value| parse_enum_color(&value))
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();

    let overrides = EnumRenderOverrides { colors, symbols };
    (!overrides.is_empty()).then_some(overrides)
}

pub enum DSType {
    Linked(Group, String),
    Hard(Group, String),
    BrokenLink(String, String),
}

pub enum GrpType {
    Soft(Group),
    Hard(Group),
    External(Group),
}

impl H5FNode {
    pub fn ensure_dataset_meta(&mut self) -> Result<&DatasetMeta, hdf5_metno::Error> {
        let pending = match &self.node {
            Node::Dataset(
                DatasetHandle::Pending { parent, name },
                DatasetMetaState::Pending(identity),
            ) => Some((parent.clone(), name.clone(), identity.clone())),
            Node::Dataset(DatasetHandle::Loaded(dataset), DatasetMetaState::Pending(identity)) => {
                let parent = dataset.as_group()?;
                Some((parent, dataset.name(), identity.clone()))
            }
            Node::Dataset(_, DatasetMetaState::Loaded(_)) => None,
            _ => return Err(hdf5_metno::Error::Internal("Not a dataset".to_string())),
        };
        let Some((parent, name, identity)) = pending else {
            return match &self.node {
                Node::Dataset(_, DatasetMetaState::Loaded(meta)) => Ok(meta),
                _ => unreachable!(),
            };
        };
        let dataset = match parent.dataset(&name) {
            Ok(dataset) => dataset,
            Err(error) => {
                self.load_error = Some(error.to_string());
                return Err(error);
            }
        };
        match materialize_dataset_meta(&dataset, identity) {
            Ok(meta) => {
                self.sync_selection_rank(meta.shape.len());
                self.node = Node::Dataset(
                    DatasetHandle::Loaded(dataset),
                    DatasetMetaState::Loaded(meta),
                );
                self.load_error = None;
            }
            Err(error) => {
                self.load_error = Some(error.to_string());
                return Err(error);
            }
        }
        match &self.node {
            Node::Dataset(_, DatasetMetaState::Loaded(meta)) => Ok(meta),
            _ => unreachable!(),
        }
    }

    pub fn full_path(&self) -> String {
        if let Some(ref name) = self.display_name {
            return name.clone();
        }
        match &self.node {
            Node::File(f) => f
                .filename()
                .split('/')
                .next_back()
                .unwrap_or("")
                .to_string(),
            Node::Group(g, _) => g
                .filename()
                .split('/')
                .next_back()
                .unwrap_or("")
                .to_string(),
            Node::Dataset(DatasetHandle::Loaded(ds), _) => ds
                .filename()
                .split('/')
                .next_back()
                .unwrap_or("")
                .to_string(),
            Node::Dataset(DatasetHandle::Pending { name, .. }, _) => name.clone(),
            Node::Broken(path) => path.clone(),
        }
    }

    pub fn name(&self) -> String {
        self.node.name()
    }

    #[cfg(test)]
    pub fn expand(&mut self) -> Result<(), hdf5_metno::Error> {
        self.read_children()?;
        if self.expanded {
            self.expanded = false;
            self.view_loaded = 50;
            return Ok(());
        }
        self.expanded = true;
        Ok(())
    }

    #[cfg(test)]
    pub fn ensure_expanded(&mut self) -> Result<(), hdf5_metno::Error> {
        self.read_children()?;
        if !self.expanded {
            self.expanded = true;
        }
        Ok(())
    }

    pub fn collapse(&mut self) {
        self.expanded = false;
    }

    #[cfg(test)]
    pub fn expand_toggle(&mut self) -> Result<(), hdf5_metno::Error> {
        if self.expanded {
            self.collapse();
        } else {
            self.expand()?;
        }
        Ok(())
    }

    #[cfg(test)]
    fn read_children(&mut self) -> Result<(), hdf5_metno::Error> {
        let result = self.read_children_once();
        self.load_error = result.as_ref().err().map(ToString::to_string);
        result
    }

    fn read_children_once(&mut self) -> Result<(), hdf5_metno::Error> {
        if self.read {
            return Ok(());
        }
        if matches!(self.node, Node::Broken(_)) {
            self.read = true;
            return Ok(());
        }

        if matches!(self.node, Node::Dataset(_, _)) {
            let meta = self.ensure_dataset_meta()?.clone();
            let Node::Dataset(DatasetHandle::Loaded(dataset), _) = &self.node else {
                unreachable!()
            };
            if !meta.is_compound_container() {
                self.read = true;
                return Ok(());
            }
            let children = synthetic_compound_children(dataset, &meta)?;
            self.children = children;
            self.read = true;
            return Ok(());
        }

        let has_children = match &self.node {
            Node::File(file) => file,
            Node::Group(group, _) => group,
            Node::Broken(_) => unreachable!("It should be guarded by the previous match"),
            Node::Dataset(_, _) => unreachable!("It should be guarded by the previous match"),
        };

        let (
            hard_groups,
            external_groups,
            soft_groups,
            hard_datasets,
            external_datasets,
            soft_datasets,
            broken_externals,
        ) = has_children.iter_visit_default(
            (vec![], vec![], vec![], vec![], vec![], vec![], vec![]),
            |group, name, link, nodes| {
                let is_link = link.link_type != LinkType::Hard;
                match group.loc_type_by_name(name) {
                    Ok(LocationType::Group) => {
                        if let Ok(child) = group.group(name) {
                            match link.link_type {
                                LinkType::Hard => nodes.0.push(child),
                                LinkType::External => nodes.1.push(child),
                                LinkType::Soft => nodes.2.push(child),
                            }
                        } else if link.link_type == LinkType::External {
                            nodes
                                .6
                                .push((name.to_string(), group.filename().to_string()));
                        }
                    }
                    Ok(LocationType::Dataset) => {
                        if is_link {
                            match link.link_type {
                                LinkType::External => {
                                    nodes.4.push((group.clone(), name.to_string()))
                                }
                                LinkType::Soft => nodes.5.push((group.clone(), name.to_string())),
                                _ => {}
                            }
                        } else {
                            nodes.3.push((group.clone(), name.to_string()));
                        }
                    }
                    Ok(_) if link.link_type == LinkType::External => nodes
                        .6
                        .push((name.to_string(), group.filename().to_string())),
                    Ok(_) => {}
                    Err(_) if link.link_type == LinkType::External => nodes
                        .6
                        .push((name.to_string(), group.filename().to_string())),
                    Err(_) => {}
                }
                true
            },
        )?;

        let groups = hard_groups
            .into_iter()
            .map(GrpType::Hard)
            .chain(external_groups.into_iter().map(GrpType::External))
            .chain(soft_groups.into_iter().map(GrpType::Soft))
            .collect::<Vec<_>>();
        let mut datasets = external_datasets
            .into_iter()
            .map(|(group, name)| DSType::Linked(group, name))
            .collect::<Vec<_>>();
        datasets.extend(
            broken_externals
                .into_iter()
                .map(|(name, filename)| DSType::BrokenLink(name, filename)),
        );
        datasets.extend(
            hard_datasets
                .into_iter()
                .map(|(group, name)| DSType::Hard(group, name)),
        );
        datasets.extend(
            soft_datasets
                .into_iter()
                .map(|(group, name)| DSType::Linked(group, name)),
        );

        let mut children = Vec::new();
        for wrapped_g in groups {
            let (g_maybe, is_link) = match wrapped_g {
                GrpType::Hard(g) => (Some(g), false),
                GrpType::External(g) => (Some(g), true),
                GrpType::Soft(g) => (Some(g), true),
            };
            let Some(g) = g_maybe else {
                continue;
            };
            let display_name = g
                .name()
                .split('/')
                .next_back()
                .unwrap_or("Hidden")
                .to_string();

            let meta = GroupMeta {
                is_link,
                has_children: !g.is_empty(),
                display_name,
                filename: g.filename().to_string(),
                preview_expr: g
                    .attr("H5V_PREVIEW_EXPR")
                    .ok()
                    .and_then(|a| a.read_scalar::<VarLenUnicode>().ok().map(|v| v.to_string())),
            };
            children.push(Rc::new(RefCell::new(H5FNode::new(Node::Group(g, meta)))));
        }
        for wrapped_ds in datasets {
            let Some(node) = build_dataset_node(wrapped_ds)? else {
                continue;
            };
            children.push(Rc::new(RefCell::new(H5FNode::new(node))));
        }
        self.children = children;
        self.read = true;
        Ok(())
    }
}

pub fn enumerate_group_children(node: &Node) -> Result<Vec<Node>, hdf5_metno::Error> {
    let mut enumerated = H5FNode::new(node.clone());
    enumerated.read_children_once()?;
    Ok(enumerated
        .children
        .iter()
        .map(|child| child.borrow().node.clone())
        .collect())
}

impl H5FNode {
    pub fn enumeration_node(&self) -> Option<Node> {
        match &self.node {
            Node::File(file) => Some(Node::File(file.clone())),
            Node::Group(group, meta) => Some(Node::Group(group.clone(), meta.clone())),
            Node::Dataset(_, _) if self.is_compound_container() => Some(self.node.clone()),
            _ => None,
        }
    }

    pub fn apply_enumerated_children(&mut self, children: Vec<Node>) {
        self.children = children
            .into_iter()
            .map(|node| Rc::new(RefCell::new(H5FNode::new(node))))
            .collect();
        self.read = true;
        self.loading = false;
        self.load_error = None;
    }

    pub fn apply_enumeration_error(&mut self, error: String) {
        self.loading = false;
        self.load_error = Some(error);
    }
}

fn build_dataset_node(wrapped_ds: DSType) -> Result<Option<Node>, hdf5_metno::Error> {
    let (parent, name, is_link, link_name, display_name, broken_node) = match wrapped_ds {
        DSType::Hard(parent, name) => (Some(parent), Some(name.clone()), false, None, name, None),
        DSType::Linked(parent, link_name) => (
            Some(parent),
            Some(link_name.clone()),
            true,
            Some(link_name.clone()),
            link_name,
            None,
        ),
        DSType::BrokenLink(name, _fname) => (
            None,
            None,
            true,
            None,
            String::new(),
            Some(Node::Broken(name)),
        ),
    };

    if let Some(broken_node) = broken_node {
        return Ok(Some(broken_node));
    }

    let (Some(parent), Some(name)) = (parent, name) else {
        return Ok(None);
    };
    let is_compound_container = parent
        .dataset(&name)
        .ok()
        .and_then(|dataset| dataset.dtype().ok())
        .is_some_and(|dtype| {
            sync(|| {
                #[cfg(test)]
                assert!(hdf5_metno_sys::LOCK.is_owned_by_current_thread());
                unsafe { H5Tget_class(dtype.id()) == H5T_COMPOUND }
            })
        });
    let identity = DatasetIdentity {
        display_name,
        is_link,
        link_name,
        path: format!("{}/{}", parent.name().trim_end_matches('/'), name),
        is_compound_container,
    };
    Ok(Some(Node::Dataset(
        DatasetHandle::Pending { parent, name },
        DatasetMetaState::Pending(identity),
    )))
}

fn materialize_dataset_meta(
    dataset: &Dataset,
    identity: DatasetIdentity,
) -> Result<DatasetMeta, hdf5_metno::Error> {
    let dtype = dataset.dtype()?;
    let data_bytesize = dtype.size();
    let (dtype_desc, unsupported_reason) = match dtype.to_descriptor() {
        Ok(dtype_desc) => (dtype_desc, None),
        Err(err) => (TypeDescriptor::VarLenAscii, Some(err.to_string())),
    };

    let mut shape = dataset.shape();
    let total_elems = dataset.size();
    if shape.is_empty() {
        shape.push(total_elems);
        shape.push(1);
    }
    let compound_projection = match (&dtype_desc, unsupported_reason.as_ref()) {
        (_, Some(_)) => None,
        (hdf5_metno::types::TypeDescriptor::Compound(compound), None) => {
            Some(root_compound_projection(&dataset.name(), compound.clone()))
        }
        _ => None,
    };
    let meta = build_dataset_meta(
        &dataset,
        identity.display_name,
        identity.is_link,
        identity.link_name,
        dtype_desc,
        compound_projection,
        shape,
        data_bytesize,
        total_elems,
        unsupported_reason,
    )?;
    Ok(meta)
}

fn synthetic_compound_children(
    dataset: &Dataset,
    meta: &DatasetMeta,
) -> Result<Vec<Rc<RefCell<H5FNode>>>, hdf5_metno::Error> {
    let Some(children) = super::compound_children(meta) else {
        return Ok(vec![]);
    };
    let mut out = Vec::with_capacity(children.len());
    for projection in children {
        let child_display_name = projection
            .field_path
            .last()
            .map(|segment| segment.name.clone())
            .unwrap_or_else(|| meta.display_name.clone());
        let child_meta = build_dataset_meta(
            dataset,
            child_display_name,
            meta.is_link,
            meta.link_name.clone(),
            projection.field_type.clone(),
            Some(projection),
            meta.shape.clone(),
            meta.data_bytesize,
            meta.total_elems,
            None,
        )?;
        out.push(Rc::new(RefCell::new(H5FNode::new(Node::Dataset(
            DatasetHandle::Loaded(dataset.clone()),
            DatasetMetaState::Loaded(child_meta),
        )))));
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn build_dataset_meta(
    dataset: &Dataset,
    display_name: String,
    is_link: bool,
    link_name: Option<String>,
    type_descriptor: hdf5_metno::types::TypeDescriptor,
    compound_projection: Option<CompoundFieldProjection>,
    shape: Vec<usize>,
    data_bytesize: usize,
    total_elems: usize,
    unsupported_reason: Option<String>,
) -> Result<DatasetMeta, hdf5_metno::Error> {
    fn projected_matrixable(
        type_descriptor: &hdf5_metno::types::TypeDescriptor,
    ) -> Option<MatrixRenderType> {
        match type_descriptor {
            hdf5_metno::types::TypeDescriptor::FixedArray(_, _) => Some(MatrixRenderType::Strings),
            _ => is_type_matrixable(type_descriptor),
        }
    }

    let is_compound_container = compound_projection
        .as_ref()
        .and_then(|projection| projection.current_compound_type())
        .is_some();
    let is_unsupported = unsupported_reason.is_some();
    let is_boolean = matches!(type_descriptor, TypeDescriptor::Boolean)
        || (compound_projection.is_none()
            && matches!(type_descriptor, TypeDescriptor::Unsigned(IntSize::U1))
            && dataset
                .attr("H5V_INFERRED_TYPE")
                .ok()
                .and_then(|attr| attr.read_scalar::<VarLenUnicode>().ok())
                .is_some_and(|value| value.as_str() == "bool"));
    let total_bytes = data_bytesize * total_elems;
    let storage_required = dataset.storage_size();
    let chunk_shape = dataset.chunk();
    let highlight_attr = if is_unsupported || compound_projection.is_some() {
        None
    } else {
        dataset
            .attr("HIGHLIGHT")
            .ok()
            .filter(|attr| attr.is_scalar())
            .and_then(|attr| read_string_attr_values(&attr).ok())
            .and_then(|values| values.into_iter().next())
    };
    let image = if is_unsupported || compound_projection.is_some() {
        None
    } else {
        is_image(dataset).or_else(|| {
            let encoded_bytes = match &type_descriptor {
                TypeDescriptor::Unsigned(IntSize::U1) => !is_boolean,
                TypeDescriptor::VarLenArray(inner) => {
                    matches!(inner.as_ref(), TypeDescriptor::Unsigned(IntSize::U1))
                }
                _ => false,
            };
            let image_suffix = Path::new(&display_name)
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    ["jpg", "jpeg", "png", "gif", "webp", "bmp", "tif", "tiff"]
                        .iter()
                        .any(|suffix| ext.eq_ignore_ascii_case(suffix))
                });
            (dataset.ndim() == 1
                && encoded_bytes
                && image_suffix
                && highlight_attr
                    .as_ref()
                    .is_none_or(|hint| hint.trim().is_empty()))
            .then_some(ImageType::InferredEncoded)
        })
    };
    let filename = dataset.filename().to_string();
    let hl = if is_unsupported || compound_projection.is_some() {
        None
    } else {
        resolve_highlight_hint(highlight_attr, &display_name)
    };
    let enum_render_overrides = if is_unsupported {
        None
    } else {
        resolve_enum_render_overrides(dataset, compound_projection.as_ref(), &type_descriptor)
    };

    Ok(DatasetMeta {
        hl,
        shape,
        data_type: unsupported_reason
            .as_ref()
            .map(|_| format!("opaque[{data_bytesize} bytes]"))
            .unwrap_or_else(|| sprint_typedescriptor(&type_descriptor)),
        unsupported_reason,
        type_descriptor: type_descriptor.clone(),
        is_boolean,
        display_name,
        data_bytesize,
        total_bytes,
        storage_required,
        total_elems,
        link_name,
        chunk_shape,
        matrixable: if is_unsupported {
            Some(MatrixRenderType::Opaque)
        } else if is_compound_container {
            None
        } else if compound_projection.is_some() {
            projected_matrixable(&type_descriptor)
        } else {
            is_type_matrixable(&type_descriptor)
        },
        encoding: if is_unsupported {
            super::meta::Encoding::Unknown
        } else {
            encoding_from_dtype(&type_descriptor)
        },
        image,
        enum_render_overrides,
        is_link,
        filename,
        compound_projection,
    })
}

struct OpenFileHandle {
    file: File,
    resolved_open_mode: ResolvedOpenMode,
    snapshot_file: Option<NamedTempFile>,
}

fn default_file_builder() -> hdf5_metno::FileBuilder {
    File::with_options()
        .with_fapl(|fapl| fapl.fclose_degree(FileCloseDegree::Strong))
        .clone()
}

fn swmr_file_builder() -> hdf5_metno::FileBuilder {
    File::with_options()
        .with_fapl(|fapl| fapl.fclose_degree(FileCloseDegree::Strong).libver_v110())
        .clone()
}

fn snapshot_file_parent(file_path: &str) -> Result<&Path, hdf5_metno::Error> {
    Path::new(file_path).parent().ok_or_else(|| {
        hdf5_metno::Error::from(format!(
            "Failed to create snapshot for '{file_path}': path has no parent directory"
        ))
    })
}

fn open_snapshot_file(file_path: &str) -> Result<OpenFileHandle, hdf5_metno::Error> {
    let parent = snapshot_file_parent(file_path)?;
    let snapshot = tempfile::Builder::new()
        .prefix(".h5v-snapshot-")
        .suffix(".h5")
        .tempfile_in(parent)
        .map_err(|error| {
            hdf5_metno::Error::from(format!(
                "Failed to create snapshot for '{file_path}' in '{}': {error}",
                parent.display()
            ))
        })?;
    fs::copy(file_path, snapshot.path()).map_err(|error| {
        hdf5_metno::Error::from(format!(
            "Failed to copy '{file_path}' into snapshot '{}': {error}",
            snapshot.path().display()
        ))
    })?;
    let file = default_file_builder().open(snapshot.path())?;
    Ok(OpenFileHandle {
        file,
        resolved_open_mode: ResolvedOpenMode::ReadSnapshot,
        snapshot_file: Some(snapshot),
    })
}

fn open_readonly_file(
    file_path: &str,
    read_mode: ReadOpenMode,
) -> Result<OpenFileHandle, hdf5_metno::Error> {
    match read_mode {
        ReadOpenMode::Standard => Ok(OpenFileHandle {
            file: default_file_builder().open(file_path)?,
            resolved_open_mode: ResolvedOpenMode::ReadOnly,
            snapshot_file: None,
        }),
        ReadOpenMode::Swmr => Ok(OpenFileHandle {
            file: swmr_file_builder().open_as(file_path, OpenMode::ReadSWMR)?,
            resolved_open_mode: ResolvedOpenMode::ReadSwmr,
            snapshot_file: None,
        }),
        ReadOpenMode::Snapshot => open_snapshot_file(file_path),
        ReadOpenMode::Auto => {
            let standard_error = match open_readonly_file(file_path, ReadOpenMode::Standard) {
                Ok(handle) => return Ok(handle),
                Err(error) => error,
            };
            let swmr_error = match open_readonly_file(file_path, ReadOpenMode::Swmr) {
                Ok(handle) => return Ok(handle),
                Err(error) => error,
            };
            match open_readonly_file(file_path, ReadOpenMode::Snapshot) {
                Ok(handle) => Ok(handle),
                Err(snapshot_error) => Err(hdf5_metno::Error::from(format!(
                    "Failed to open HDF5 file '{file_path}' in auto read-only mode (standard: {}; SWMR: {}; snapshot: {})",
                    standard_error, swmr_error, snapshot_error
                ))),
            }
        }
    }
}

impl H5F {
    pub fn open(
        file_path: String,
        linked: bool,
        requested_open_mode: RequestedOpenMode,
    ) -> Result<Self, hdf5_metno::Error> {
        let OpenFileHandle {
            file,
            resolved_open_mode,
            snapshot_file,
        } = match requested_open_mode {
            RequestedOpenMode::Write => OpenFileHandle {
                file: default_file_builder().open_rw(&file_path)?,
                resolved_open_mode: ResolvedOpenMode::Write,
                snapshot_file: None,
            },
            RequestedOpenMode::Read(read_mode) => open_readonly_file(&file_path, read_mode)?,
        };

        let member_count = file.len();
        let mut h5node = H5FNode::new(Node::File(file.clone()));
        if linked {
            h5node.display_name = Some(
                crate::configure::configured_symbol(|symbols| symbols.badge.linked_root_suffix)
                    .replace("{count}", &member_count.to_string()),
            );
        }

        let root = Rc::new(RefCell::new(h5node));

        Ok(Self {
            root,
            file,
            requested_open_mode,
            resolved_open_mode,
            snapshot_file,
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[allow(clippy::expect_used)]
mod tests {
    use std::str::FromStr;

    use hdf5_metno::types::{
        CompoundField, CompoundType, EnumMember, EnumType, IntSize, TypeDescriptor, VarLenUnicode,
    };
    use ratatui::style::Color;

    use super::{
        build_dataset_meta, build_dataset_node, enum_render_attr_names, enumerate_group_children,
        highlight_hint_from_name, materialize_dataset_meta, parse_enum_color,
        resolve_enum_render_overrides, resolve_highlight_hint, DSType, ReadOpenMode,
        RequestedOpenMode, ResolvedOpenMode, H5F,
    };
    use crate::h5f::{
        DatasetHandle, DatasetIdentity, DatasetMeta, DatasetMetaState, H5FNode, HasName, ImageType,
        Node,
    };
    use crate::ui::render::MatrixRenderType;
    use crate::ui::state::ContentShowMode;

    fn image_meta(dataset: &hdf5_metno::Dataset, display_name: &str) -> DatasetMeta {
        materialize_dataset_meta(
            dataset,
            DatasetIdentity {
                display_name: display_name.to_string(),
                is_link: false,
                link_name: None,
                path: dataset.name(),
                is_compound_container: false,
            },
        )
        .expect("materialize image metadata")
    }

    fn image_attr(dataset: &hdf5_metno::Dataset, name: &str, value: &str) {
        dataset
            .new_attr::<VarLenUnicode>()
            .create(name)
            .expect("create image metadata attribute")
            .write_scalar(&VarLenUnicode::from_str(value).expect("encode metadata"))
            .expect("write image metadata attribute");
    }

    #[test]
    fn inferred_image_metadata_accepts_all_suffixes_and_case_for_encoded_storage() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("create file");
        for (kind, descriptor) in [
            ("stream", TypeDescriptor::Unsigned(IntSize::U1)),
            (
                "frames",
                TypeDescriptor::VarLenArray(Box::new(TypeDescriptor::Unsigned(IntSize::U1))),
            ),
        ] {
            let dataset = file
                .new_dataset_builder()
                .empty_as(&descriptor)
                .shape([2])
                .create(kind)
                .expect("create encoded storage");
            for suffix in ["jpg", "jpeg", "png", "gif", "webp", "bmp", "tif", "tiff"] {
                for suffix in [
                    suffix.to_string(),
                    suffix.to_ascii_uppercase(),
                    format!("{}{}", &suffix[..1].to_ascii_uppercase(), &suffix[1..]),
                ] {
                    let name = format!("photo.backup.{suffix}");
                    let meta = image_meta(&dataset, &name);
                    assert!(
                        matches!(meta.image, Some(ImageType::InferredEncoded)),
                        "{kind}: {name}"
                    );
                    assert_eq!(
                        meta.hl.as_deref(),
                        Some(suffix.to_ascii_lowercase().as_str())
                    );
                    let node = H5FNode::new(Node::Dataset(
                        DatasetHandle::Loaded(dataset.clone()),
                        DatasetMetaState::Loaded(meta),
                    ));
                    assert_eq!(
                        node.content_show_modes(),
                        vec![ContentShowMode::Matrix, ContentShowMode::Preview],
                        "{kind}: {name}"
                    );
                }
            }
            for name in [
                "photo",
                "photo.png.txt",
                "photo.png.",
                "photo.png ",
                "photo.svg",
                "folder.png/photo",
                "photo.jpgg",
            ] {
                assert!(image_meta(&dataset, name).image.is_none(), "{kind}: {name}");
            }
        }
    }

    #[test]
    fn inferred_image_metadata_rejects_non_encoded_shapes_and_types() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("create file");
        for (index, descriptor) in [
            TypeDescriptor::Unsigned(IntSize::U1),
            TypeDescriptor::VarLenArray(Box::new(TypeDescriptor::Unsigned(IntSize::U1))),
        ]
        .iter()
        .enumerate()
        {
            for (shape_index, shape) in [vec![], vec![2, 2], vec![1, 2, 3]].iter().enumerate() {
                let name = format!("shape_{index}_{shape_index}.png");
                let dataset = file
                    .new_dataset_builder()
                    .empty_as(descriptor)
                    .shape(shape.clone())
                    .create(name.as_str())
                    .expect("create non-stream storage");
                assert!(image_meta(&dataset, &name).image.is_none(), "{name}");
            }
        }
        for (index, descriptor) in [
            TypeDescriptor::Integer(IntSize::U1),
            TypeDescriptor::Unsigned(IntSize::U2),
            TypeDescriptor::Float(hdf5_metno::types::FloatSize::U8),
            TypeDescriptor::Boolean,
            TypeDescriptor::Enum(sample_enum()),
            TypeDescriptor::FixedAscii(32),
            TypeDescriptor::FixedUnicode(32),
            TypeDescriptor::VarLenAscii,
            TypeDescriptor::VarLenUnicode,
            TypeDescriptor::FixedArray(Box::new(TypeDescriptor::Unsigned(IntSize::U1)), 4),
            TypeDescriptor::VarLenArray(Box::new(TypeDescriptor::Unsigned(IntSize::U2))),
        ]
        .iter()
        .enumerate()
        {
            let name = format!("type_{index}.png");
            let dataset = file
                .new_dataset_builder()
                .empty_as(descriptor)
                .shape([2])
                .create(name.as_str())
                .expect("create non-encoded storage");
            assert!(
                image_meta(&dataset, &name).image.is_none(),
                "{descriptor:?}"
            );
        }
    }

    #[test]
    fn inferred_image_metadata_does_not_follow_path_or_base64_strings() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("create file");
        let strings = [
            "/tmp/external-image.png",
            "https://example.com/image.jpg",
            "data:image/png;base64,iVBORw0KGgo=",
        ]
        .map(|s| VarLenUnicode::from_str(s).expect("encode string"));
        let dataset = file
            .new_dataset_builder()
            .with_data(&strings)
            .create("paths.png")
            .expect("create paths");
        assert!(image_meta(&dataset, "paths.png").image.is_none());
        assert_eq!(
            dataset.read_raw::<VarLenUnicode>().expect("read strings"),
            strings
        );
    }

    #[test]
    fn inferred_image_metadata_respects_explicit_highlight_but_not_name_highlight() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("create file");
        for (index, hint) in [None, Some(""), Some(" \t "), Some(" JSON "), Some("png")]
            .into_iter()
            .enumerate()
        {
            let name = format!("photo_{index}.png");
            let dataset = file
                .new_dataset::<u8>()
                .shape([2])
                .create(name.as_str())
                .expect("create dataset");
            if let Some(hint) = hint {
                image_attr(&dataset, "HIGHLIGHT", hint);
            }
            let meta = image_meta(&dataset, &name);
            let explicit = hint.is_some_and(|hint| !hint.trim().is_empty());
            assert_eq!(meta.image.is_some(), !explicit, "{hint:?}");
            assert_eq!(
                meta.hl,
                resolve_highlight_hint(hint.map(str::to_string), &name)
            );
        }
    }

    #[test]
    fn inferred_image_metadata_respects_ascii_highlight_attributes() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("create file");
        for (index, hint) in ["json", "   "].into_iter().enumerate() {
            for fixed in [false, true] {
                let name = format!("ascii_{index}_{fixed}.png");
                let dataset = file
                    .new_dataset::<u8>()
                    .shape([2])
                    .create(name.as_str())
                    .expect("create dataset");
                if fixed {
                    dataset
                        .new_attr::<hdf5_metno::types::FixedAscii<8>>()
                        .create("HIGHLIGHT")
                        .expect("create fixed hint")
                        .write_scalar(
                            &hdf5_metno::types::FixedAscii::<8>::from_ascii(hint)
                                .expect("encode hint"),
                        )
                        .expect("write hint");
                } else {
                    dataset
                        .new_attr::<hdf5_metno::types::VarLenAscii>()
                        .create("HIGHLIGHT")
                        .expect("create varlen hint")
                        .write_scalar(
                            &hdf5_metno::types::VarLenAscii::from_ascii(hint).expect("encode hint"),
                        )
                        .expect("write hint");
                }
                let meta = image_meta(&dataset, &name);
                assert_eq!(meta.image.is_some(), hint.trim().is_empty(), "{name}");
                assert_eq!(
                    meta.hl,
                    resolve_highlight_hint(Some(hint.to_string()), &name)
                );
            }
        }
    }

    #[test]
    fn inferred_image_metadata_preserves_explicit_images_even_with_highlight() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("create file");
        for subclass in [
            "IMAGE_JPEG",
            "IMAGE_PNG",
            "IMAGE_GRAYSCALE",
            "IMAGE_BITMAP",
            "IMAGE_TRUECOLOR",
            "IMAGE_INDEXED",
        ] {
            let dataset = file
                .new_dataset::<u8>()
                .shape([2])
                .create(subclass)
                .expect("create dataset");
            image_attr(&dataset, "CLASS", "IMAGE");
            image_attr(&dataset, "IMAGE_SUBCLASS", subclass);
            image_attr(&dataset, "INTERLACE_MODE", "INTERLACE_PIXEL");
            assert_eq!(
                std::mem::discriminant(
                    image_meta(&dataset, "photo.gif")
                        .image
                        .as_ref()
                        .expect("explicit image")
                ),
                std::mem::discriminant(
                    &crate::ui::render::is_image(&dataset).expect("recognized image")
                ),
                "{subclass} without HIGHLIGHT"
            );
            image_attr(&dataset, "HIGHLIGHT", "json");
            let meta = image_meta(&dataset, "photo.gif");
            assert_eq!(
                std::mem::discriminant(meta.image.as_ref().expect("explicit image")),
                std::mem::discriminant(
                    &crate::ui::render::is_image(&dataset).expect("recognized image")
                ),
                "{subclass}"
            );
            assert!(!matches!(meta.image, Some(ImageType::InferredEncoded)));
            assert_eq!(meta.hl.as_deref(), Some("json"));
        }
    }

    #[test]
    fn inferred_image_metadata_uses_link_display_name_not_target_name() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("create file");
        for (target, alias, expected) in
            [("bytes", "alias.PNG", true), ("target.png", "alias", false)]
        {
            file.new_dataset::<u8>()
                .shape([2])
                .create(target)
                .expect("create dataset");
            file.link_soft(&format!("/{target}"), alias)
                .expect("create alias");
            let mut node = H5FNode::new(
                build_dataset_node(DSType::Linked(
                    file.as_group().expect("root"),
                    alias.to_string(),
                ))
                .expect("build node")
                .expect("dataset node"),
            );
            let meta = node.ensure_dataset_meta().expect("load metadata");
            assert_eq!(meta.image.is_some(), expected, "{alias}");
            assert_eq!(meta.display_name, alias);
        }
    }

    #[test]
    fn inferred_image_metadata_rejects_compound_projections_and_unsupported_bytes() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("create file");
        let descriptor = TypeDescriptor::Compound(CompoundType {
            fields: vec![CompoundField::new(
                "photo.png",
                TypeDescriptor::Unsigned(IntSize::U1),
                0,
                0,
            )],
            size: 1,
        });
        let dataset = file
            .new_dataset_builder()
            .empty_as(&descriptor)
            .shape([2])
            .create("records.png")
            .expect("create compound");
        let meta = image_meta(&dataset, "records.png");
        assert!(meta.image.is_none());
        let children = super::synthetic_compound_children(&dataset, &meta).expect("project fields");
        assert_eq!(children.len(), 1);
        assert!(children[0]
            .borrow_mut()
            .ensure_dataset_meta()
            .expect("projected metadata")
            .image
            .is_none());
        let dataset = file
            .new_dataset::<u8>()
            .shape([2])
            .create("opaque.png")
            .expect("create dataset");
        let meta = build_dataset_meta(
            &dataset,
            "opaque.png".to_string(),
            false,
            None,
            TypeDescriptor::Unsigned(IntSize::U1),
            None,
            vec![2],
            1,
            2,
            Some("unsupported".to_string()),
        )
        .expect("opaque metadata");
        assert!(meta.image.is_none());
    }

    fn sample_enum() -> EnumType {
        EnumType {
            size: IntSize::U1,
            signed: false,
            members: vec![
                EnumMember {
                    name: "Green".to_string(),
                    value: 1,
                },
                EnumMember {
                    name: "Amber".to_string(),
                    value: 2,
                },
                EnumMember {
                    name: "Red".to_string(),
                    value: 3,
                },
            ],
        }
    }

    #[test]
    fn explicit_snapshot_mode_opens_a_copied_file() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("failed to create source file");
        let file = hdf5_metno::File::create(temp.path()).expect("failed to create hdf5 file");
        file.new_dataset_builder()
            .with_data(&[1_u8, 2, 3])
            .create("values")
            .expect("failed to create dataset");
        file.close().expect("failed to close source hdf5 file");

        let opened = H5F::open(
            temp.path().to_string_lossy().into_owned(),
            false,
            RequestedOpenMode::Read(ReadOpenMode::Snapshot),
        )
        .expect("failed to open snapshot mode");

        assert_eq!(opened.resolved_open_mode, ResolvedOpenMode::ReadSnapshot);
        assert!(opened.snapshot_file.is_some());
        assert_ne!(
            opened.file.filename(),
            temp.path().to_string_lossy().as_ref(),
            "snapshot mode should open the copied temp file"
        );
    }

    #[test]
    fn auto_mode_uses_standard_read_for_normal_files() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("failed to create source file");
        let file = hdf5_metno::File::create(temp.path()).expect("failed to create hdf5 file");
        file.close().expect("failed to close source hdf5 file");

        let opened = H5F::open(
            temp.path().to_string_lossy().into_owned(),
            false,
            RequestedOpenMode::Read(ReadOpenMode::Auto),
        )
        .expect("failed to open auto mode");

        assert_eq!(opened.resolved_open_mode, ResolvedOpenMode::ReadOnly);
        assert!(opened.snapshot_file.is_none());
    }

    #[test]
    fn opening_does_not_enumerate_root_children() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("failed to create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("failed to create hdf5 file");
        file.create_group("wide-root-member")
            .expect("failed to create group");
        file.close().expect("failed to close hdf5 file");

        let opened = H5F::open(
            temp.path().to_string_lossy().into_owned(),
            false,
            RequestedOpenMode::Read(ReadOpenMode::Standard),
        )
        .expect("failed to open hdf5 file");

        assert!(!opened.root.borrow().read);
        assert!(opened.root.borrow().children.is_empty());
    }

    #[test]
    fn expanding_a_group_does_not_read_nested_groups() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("failed to create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("failed to create hdf5 file");
        let parent = file
            .create_group("parent")
            .expect("failed to create parent group");
        let nested = parent
            .create_group("nested")
            .expect("failed to create nested group");
        nested
            .new_dataset_builder()
            .with_data(&[1_u8])
            .create("values")
            .expect("failed to create dataset");
        drop(nested);
        drop(parent);
        file.close().expect("failed to close hdf5 file");

        let opened = H5F::open(
            temp.path().to_string_lossy().into_owned(),
            false,
            RequestedOpenMode::Read(ReadOpenMode::Standard),
        )
        .expect("failed to open hdf5 file");
        opened
            .root
            .borrow_mut()
            .ensure_expanded()
            .expect("failed to enumerate root");
        let parent = opened.root.borrow().children[0].clone();

        parent
            .borrow_mut()
            .ensure_expanded()
            .expect("failed to expand parent group");
        let nested = parent.borrow().children[0].clone();
        assert!(!nested.borrow().read, "nested group should remain unread");

        nested
            .borrow_mut()
            .ensure_expanded()
            .expect("failed to expand nested group");
        assert_eq!(nested.borrow().children.len(), 1);
    }

    #[test]
    fn unread_groups_keep_a_direct_child_count() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("failed to create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("failed to create hdf5 file");
        file.create_group("empty")
            .expect("failed to create empty group");
        file.create_group("full")
            .expect("failed to create full group")
            .create_group("child")
            .expect("failed to create child group");

        let mut root = H5FNode::new(Node::File(file));
        root.ensure_expanded().expect("expand root");

        for child in &root.children {
            let child = child.borrow();
            let Node::Group(_, meta) = &child.node else {
                panic!("expected group");
            };
            assert!(!child.read, "groups should remain unread");
            assert_eq!(meta.has_children, meta.display_name == "full");
        }
    }

    #[test]
    fn loaded_children_are_cached_across_collapse() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("failed to create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("failed to create hdf5 file");
        let group = file.create_group("group").expect("failed to create group");
        group
            .new_dataset_builder()
            .with_data(&[1_u8])
            .create("values")
            .expect("failed to create dataset");
        drop(group);
        file.close().expect("failed to close hdf5 file");

        let opened = H5F::open(
            temp.path().to_string_lossy().into_owned(),
            false,
            RequestedOpenMode::Read(ReadOpenMode::Standard),
        )
        .expect("failed to open hdf5 file");
        opened
            .root
            .borrow_mut()
            .ensure_expanded()
            .expect("failed to enumerate root");
        let group = opened.root.borrow().children[0].clone();

        group
            .borrow_mut()
            .ensure_expanded()
            .expect("failed to expand group");
        let child = group.borrow().children[0].clone();
        assert!(group.borrow().read);

        group.borrow_mut().collapse();
        group
            .borrow_mut()
            .ensure_expanded()
            .expect("failed to re-expand group");
        assert!(std::rc::Rc::ptr_eq(&child, &group.borrow().children[0]));
    }

    #[test]
    fn root_reopens_after_collapse() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("failed to create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("failed to create hdf5 file");
        file.new_dataset_builder()
            .with_data(&[1_u8])
            .create("values")
            .expect("failed to create dataset");
        file.close().expect("failed to close hdf5 file");

        let opened = H5F::open(
            temp.path().to_string_lossy().into_owned(),
            false,
            RequestedOpenMode::Read(ReadOpenMode::Standard),
        )
        .expect("failed to open hdf5 file");
        let mut root = opened.root.borrow_mut();

        assert!(root.is_expandable());
        root.collapse();
        root.expand_toggle().expect("failed to reopen root");
        assert!(root.expanded);
        assert_eq!(root.children.len(), 1);
    }

    #[test]
    fn broken_external_links_remain_visible_in_the_tree() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("failed to create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("failed to create hdf5 file");
        let missing_target = temp.path().with_extension("missing.h5");
        file.link_external(
            missing_target.to_string_lossy().as_ref(),
            "/missing",
            "broken-external",
        )
        .expect("failed to create external link");
        file.close().expect("failed to close hdf5 file");

        let opened = H5F::open(
            temp.path().to_string_lossy().into_owned(),
            false,
            RequestedOpenMode::Read(ReadOpenMode::Standard),
        )
        .expect("failed to open hdf5 file");
        opened
            .root
            .borrow_mut()
            .ensure_expanded()
            .expect("failed to enumerate root");
        let child = opened.root.borrow().children[0].clone();
        assert!(matches!(child.borrow().node, Node::Broken(ref name) if name == "broken-external"));
    }

    #[test]
    fn highlight_attribute_takes_precedence_over_extension() {
        assert_eq!(
            resolve_highlight_hint(Some("json".to_string()), "demo.py"),
            Some("json".to_string())
        );
    }

    #[test]
    fn dataset_extension_is_used_when_attribute_is_missing() {
        assert_eq!(
            resolve_highlight_hint(None, "pipeline.yml"),
            Some("yml".to_string())
        );
    }

    #[test]
    fn blank_attribute_still_falls_back_to_extension() {
        assert_eq!(
            resolve_highlight_hint(Some("   ".to_string()), "demo.py"),
            Some("py".to_string())
        );
    }

    #[test]
    fn names_without_extensions_do_not_get_highlighting() {
        assert_eq!(highlight_hint_from_name("messages"), None);
    }

    #[test]
    fn field_scoped_enum_attr_names_fall_back_to_global_names() {
        let names = enum_render_attr_names(
            "SYMBOLS",
            Some(&crate::h5f::CompoundFieldProjection {
                field_path: vec![
                    crate::h5f::CompoundFieldPathSegment {
                        name: "status".to_string(),
                        offset: 0,
                    },
                    crate::h5f::CompoundFieldPathSegment {
                        name: "evaluation-level".to_string(),
                        offset: 1,
                    },
                ],
                field_type: TypeDescriptor::Enum(sample_enum()),
                virtual_path: "/scan/status/evaluation-level".to_string(),
            }),
        );
        assert_eq!(
            names,
            vec![
                "STATUS_EVALUATION_LEVEL_SYMBOLS".to_string(),
                "SYMBOLS".to_string()
            ]
        );
    }

    #[test]
    fn parses_named_and_hex_enum_colors() {
        assert_eq!(parse_enum_color("amber"), Some(Color::Rgb(255, 191, 0)));
        assert_eq!(parse_enum_color("#00ff7f"), Some(Color::Rgb(0, 255, 127)));
        assert_eq!(parse_enum_color(""), None);
    }

    #[test]
    fn resolve_enum_overrides_reads_dataset_string_attrs() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("failed to create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("failed to create hdf5 file");
        let dataset = file
            .new_dataset_builder()
            .with_data(&[0_u8, 1_u8, 2_u8])
            .create("values")
            .expect("failed to create dataset");

        let symbols = vec![
            VarLenUnicode::from_str("✓").expect("failed to create unicode symbol"),
            VarLenUnicode::from_str("⚠").expect("failed to create unicode symbol"),
            VarLenUnicode::from_str("✗").expect("failed to create unicode symbol"),
        ];
        dataset
            .new_attr_builder()
            .with_data(&symbols)
            .create("SYMBOLS")
            .expect("failed to create symbols attr");

        let colors = vec![
            VarLenUnicode::from_str("green").expect("failed to create color"),
            VarLenUnicode::from_str("amber").expect("failed to create color"),
            VarLenUnicode::from_str("#ff0000").expect("failed to create color"),
        ];
        dataset
            .new_attr_builder()
            .with_data(&colors)
            .create("COLORS")
            .expect("failed to create colors attr");

        let overrides =
            resolve_enum_render_overrides(&dataset, None, &TypeDescriptor::Enum(sample_enum()))
                .expect("expected enum render overrides");

        assert_eq!(
            overrides.symbols,
            vec![
                Some("✓".to_string()),
                Some("⚠".to_string()),
                Some("✗".to_string())
            ]
        );
        assert_eq!(
            overrides.colors,
            vec![
                Some(Color::Green),
                Some(Color::Rgb(255, 191, 0)),
                Some(Color::Rgb(255, 0, 0))
            ]
        );
    }

    #[test]
    fn boolean_metadata_recognizes_native_datasets() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("failed to create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("failed to create hdf5 file");
        let dataset = file
            .new_dataset_builder()
            .with_data(&[false, true])
            .create("values")
            .expect("failed to create native bool dataset");
        file.new_dataset::<bool>()
            .create("scalar")
            .expect("failed to create scalar bool dataset")
            .write_scalar(&true)
            .expect("failed to write scalar bool");

        let mut root = H5FNode::new(Node::File(file));
        root.ensure_expanded().expect("expand root");
        assert_eq!(root.children.len(), 2);
        for child in &root.children {
            let mut child = child.borrow_mut();
            let meta = child
                .ensure_dataset_meta()
                .expect("materialize bool dataset");
            assert!(meta.is_boolean);
            assert_eq!(meta.type_descriptor, TypeDescriptor::Boolean);
            assert_eq!(meta.matrixable, Some(MatrixRenderType::Uint64));
        }
        assert_eq!(
            dataset.read_raw::<bool>().expect("read bools"),
            [false, true]
        );
    }

    #[test]
    fn boolean_metadata_requires_explicit_bool_marker_for_u8() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("failed to create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("failed to create hdf5 file");

        for (name, marker, expected_boolean) in [
            ("marked", Some("bool"), true),
            ("unmarked", None, false),
            ("wrong_marker", Some("u8"), false),
            ("uppercase_marker", Some("BOOL"), false),
        ] {
            let dataset = file
                .new_dataset_builder()
                .with_data(&[0_u8, 1_u8])
                .create(name)
                .expect("failed to create u8 dataset");
            if let Some(marker) = marker {
                dataset
                    .new_attr_builder()
                    .empty::<VarLenUnicode>()
                    .create("H5V_INFERRED_TYPE")
                    .expect("failed to create importer marker")
                    .write_scalar(&VarLenUnicode::from_str(marker).expect("encode marker"))
                    .expect("failed to write importer marker");
            }
            let node = build_dataset_node(DSType::Hard(
                file.as_group().expect("open root group"),
                name.to_string(),
            ))
            .expect("build dataset node")
            .expect("dataset node");
            let mut node = H5FNode::new(node);
            let meta = node.ensure_dataset_meta().expect("materialize u8 dataset");

            assert_eq!(meta.is_boolean, expected_boolean, "{name}");
            assert_eq!(meta.type_descriptor, TypeDescriptor::Unsigned(IntSize::U1));
            assert_eq!(meta.matrixable, Some(MatrixRenderType::Uint64));
            assert_eq!(dataset.read_raw::<u8>().expect("read u8 values"), [0, 1]);
        }
    }

    #[test]
    fn boolean_metadata_ignores_bool_marker_for_non_u8() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("failed to create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("failed to create hdf5 file");

        for (name, descriptor) in [
            ("wide", TypeDescriptor::Unsigned(IntSize::U2)),
            ("signed", TypeDescriptor::Integer(IntSize::U1)),
            (
                "float",
                TypeDescriptor::Float(hdf5_metno::types::FloatSize::U8),
            ),
        ] {
            let dataset = file
                .new_dataset_builder()
                .empty_as(&descriptor)
                .shape([2])
                .create(name)
                .expect("failed to create numeric dataset");
            dataset
                .new_attr_builder()
                .empty::<VarLenUnicode>()
                .create("H5V_INFERRED_TYPE")
                .expect("failed to create importer marker")
                .write_scalar(&VarLenUnicode::from_str("bool").expect("encode marker"))
                .expect("failed to write importer marker");
            let node = build_dataset_node(DSType::Hard(
                file.as_group().expect("open root group"),
                name.to_string(),
            ))
            .expect("build dataset node")
            .expect("dataset node");
            let mut node = H5FNode::new(node);
            let meta = node
                .ensure_dataset_meta()
                .expect("materialize numeric dataset");

            assert!(!meta.is_boolean, "{name}");
            assert_eq!(meta.type_descriptor, descriptor);
        }
    }

    #[test]
    fn boolean_metadata_compound_projections_use_native_field_types() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("failed to create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("failed to create hdf5 file");
        let compound = TypeDescriptor::Compound(CompoundType {
            fields: vec![
                CompoundField::new("flag", TypeDescriptor::Boolean, 0, 0),
                CompoundField::new("value", TypeDescriptor::Unsigned(IntSize::U1), 1, 1),
            ],
            size: 2,
        });
        let dataset = file
            .new_dataset_builder()
            .empty_as(&compound)
            .shape([2])
            .create("records")
            .expect("failed to create compound dataset");
        dataset
            .new_attr_builder()
            .empty::<VarLenUnicode>()
            .create("H5V_INFERRED_TYPE")
            .expect("failed to create importer marker")
            .write_scalar(&VarLenUnicode::from_str("bool").expect("encode marker"))
            .expect("failed to write importer marker");
        let node = build_dataset_node(DSType::Hard(
            file.as_group().expect("open root group"),
            "records".to_string(),
        ))
        .expect("build compound dataset node")
        .expect("compound dataset node");
        let mut node = H5FNode::new(node);
        assert!(
            !node
                .ensure_dataset_meta()
                .expect("materialize compound")
                .is_boolean
        );
        node.ensure_expanded().expect("expand compound fields");
        assert_eq!(node.children.len(), 2);

        for child in &node.children {
            let mut child = child.borrow_mut();
            let meta = child
                .ensure_dataset_meta()
                .expect("materialize projected field");
            let is_flag = meta.display_name == "flag";
            assert_eq!(meta.is_boolean, is_flag, "{}", meta.display_name);
            assert_eq!(
                meta.type_descriptor,
                if is_flag {
                    TypeDescriptor::Boolean
                } else {
                    TypeDescriptor::Unsigned(IntSize::U1)
                }
            );
            assert_eq!(meta.matrixable, Some(MatrixRenderType::Uint64));
        }
    }

    #[test]
    fn unsupported_dataset_meta_disables_preview_features() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("failed to create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("failed to create hdf5 file");
        let dataset = file
            .new_dataset_builder()
            .with_data(&[1_u8, 2_u8, 3_u8])
            .create("values")
            .expect("failed to create dataset");

        let meta = build_dataset_meta(
            &dataset,
            "values".to_string(),
            false,
            None,
            TypeDescriptor::VarLenAscii,
            None,
            dataset.shape(),
            1,
            dataset.size(),
            Some("Unsupported datatype class".to_string()),
        )
        .expect("failed to build dataset meta");

        assert_eq!(meta.data_type, "opaque[1 bytes]".to_string());
        assert_eq!(
            meta.unsupported_reason.as_deref(),
            Some("Unsupported datatype class")
        );
        assert_eq!(meta.matrixable, Some(MatrixRenderType::Opaque));
        assert!(meta.image.is_none());
        assert!(meta.enum_render_overrides.is_none());
    }

    #[test]
    fn linked_dataset_nodes_preserve_link_name_metadata() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("failed to create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("failed to create hdf5 file");
        file.new_dataset_builder()
            .with_data(&[1_u8, 2_u8, 3_u8])
            .create("target")
            .expect("failed to create dataset");
        file.link_soft("/target", "alias")
            .expect("failed to create alias");

        let node = build_dataset_node(DSType::Linked(
            file.as_group().expect("open root group"),
            "alias".to_string(),
        ))
        .expect("failed to build linked dataset node")
        .expect("expected linked dataset node");

        let mut node = H5FNode::new(node);
        let meta = node
            .ensure_dataset_meta()
            .expect("materialize linked dataset");
        assert!(meta.is_link);
        assert_eq!(meta.link_name.as_deref(), Some("alias"));
    }

    #[test]
    fn group_expansion_keeps_dataset_metadata_pending_until_used() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("failed to create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("failed to create hdf5 file");
        file.new_dataset_builder()
            .with_data(&[1_u16, 2_u16])
            .create("values")
            .expect("failed to create dataset");
        let mut root = H5FNode::new(Node::File(file));

        root.ensure_expanded().expect("expand root");
        let child = root.children[0].clone();
        assert!(matches!(
            child.borrow().node,
            Node::Dataset(_, DatasetMetaState::Pending(_))
        ));
        assert!(!child.borrow().is_expandable());

        child
            .borrow_mut()
            .ensure_dataset_meta()
            .expect("materialize dataset");
        assert!(matches!(
            child.borrow().node,
            Node::Dataset(_, DatasetMetaState::Loaded(_))
        ));
        assert_eq!(child.borrow().selected_indexes, vec![0]);
        child
            .borrow_mut()
            .ensure_dataset_meta()
            .expect("use cached metadata");
    }

    #[test]
    fn pending_compound_datasets_have_their_tree_icon_and_expander() {
        let _guard = crate::test_support::hdf5_test_guard();
        let temp = tempfile::NamedTempFile::new().expect("failed to create temp file");
        let file = hdf5_metno::File::create(temp.path()).expect("failed to create hdf5 file");
        let compound = TypeDescriptor::Compound(CompoundType {
            fields: vec![CompoundField::new(
                "value",
                TypeDescriptor::Unsigned(IntSize::U1),
                0,
                0,
            )],
            size: 1,
        });
        file.new_dataset_builder()
            .empty_as(&compound)
            .shape([1])
            .create("records")
            .expect("failed to create compound dataset");
        file.new_dataset_builder()
            .with_data(&[1_u8])
            .create("values")
            .expect("failed to create ordinary dataset");

        let children = enumerate_group_children(&Node::File(file)).expect("enumerate root");
        let compound = H5FNode::new(
            children
                .iter()
                .find(|node| node.name() == "records")
                .expect("compound dataset")
                .clone(),
        );
        let ordinary = H5FNode::new(
            children
                .iter()
                .find(|node| node.name() == "values")
                .expect("ordinary dataset")
                .clone(),
        );

        assert!(matches!(
            compound.node,
            Node::Dataset(_, DatasetMetaState::Pending(_))
        ));
        assert!(compound.is_expandable());
        assert_eq!(
            compound.icon(),
            crate::configure::configured_symbol(|symbols| symbols.tree.compound_container_icon)
        );
        assert!(!ordinary.is_expandable());
    }
}
