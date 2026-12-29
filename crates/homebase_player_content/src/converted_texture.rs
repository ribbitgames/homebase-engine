use bevy::asset::RenderAssetUsages;
use bevy::asset::io::Reader;
use bevy::asset::{AssetLoader, LoadContext};
use bevy::image::Image;
use bevy::reflect::TypePath;
use homebase_content::formats::MIPS_MAGIC;
use wgpu_types::{Extent3d, TextureDimension, TextureFormat};

/// Loads the converters' mip chains (`.hbmips`) as an [`Image`] with every level, without
/// decoding anything.
#[derive(Default, TypePath)]
pub struct ConvertedTextureLoader;

#[derive(Debug, thiserror::Error)]
pub enum ConvertedTextureError {
    #[error("could not read the converted texture")]
    Read(#[from] std::io::Error),
    #[error("not a converted texture")]
    NotConverted,
    #[error("the converted texture should be {expected} bytes but is {actual}")]
    WrongLength { expected: usize, actual: usize },
}

const HEADER: usize = 20;

impl AssetLoader for ConvertedTextureLoader {
    type Asset = Image;
    type Settings = ();
    type Error = ConvertedTextureError;

    async fn load(
        &self,
        reader: &mut dyn Reader,
        _settings: &(),
        _load_context: &mut LoadContext<'_>,
    ) -> Result<Image, ConvertedTextureError> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await?;
        if bytes.get(..MIPS_MAGIC.len()) != Some(MIPS_MAGIC.as_slice()) {
            return Err(ConvertedTextureError::NotConverted);
        }
        let width = read_u32(&bytes, 8)?;
        let height = read_u32(&bytes, 12)?;
        let levels = read_u32(&bytes, 16)?;
        let expected = HEADER + mip_chain_size(width, height, levels);
        if bytes.len() != expected {
            return Err(ConvertedTextureError::WrongLength {
                expected,
                actual: bytes.len(),
            });
        }
        let mut image = Image::new_uninit(
            Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::default(),
        );
        image.texture_descriptor.mip_level_count = levels;
        image.data = Some(bytes.split_off(HEADER));
        Ok(image)
    }

    fn extensions(&self) -> &[&str] {
        &["hbmips"]
    }
}

fn read_u32(bytes: &[u8], at: usize) -> Result<u32, ConvertedTextureError> {
    let field = bytes
        .get(at..at + 4)
        .and_then(|field| <[u8; 4]>::try_from(field).ok())
        .ok_or(ConvertedTextureError::NotConverted)?;
    Ok(u32::from_le_bytes(field))
}

fn mip_chain_size(width: u32, height: u32, levels: u32) -> usize {
    (0..levels)
        .map(|level| {
            let width = (width >> level).max(1) as usize;
            let height = (height >> level).max(1) as usize;
            width * height * 4
        })
        .sum()
}
