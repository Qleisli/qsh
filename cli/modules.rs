use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;

use crate::abi::{ExportDeclaration, ModuleDeclaration, Registry};

// Match the bounded Qleisli project loader when capturing sources to link.
const MAX_FILE_BYTES: u64 = 1 << 20;
const MAX_MODULE_BYTES: usize = 16 << 20;

pub(crate) struct BatchInput {
    pub(crate) text: String,
    directory: Result<Directory, String>,
}

impl BatchInput {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let (path, directory) = match fs::canonicalize(path) {
            Ok(resolved) => {
                let directory = resolved
                    .parent()
                    .ok_or_else(|| "expected a batch file".into())
                    .and_then(|root| {
                        Directory::open(root)
                            .map_err(|error| format!("{}: {error}", root.display()))
                    });
                (resolved, directory)
            }
            Err(error) => (path.to_owned(), Err(error.to_string())),
        };
        let mut text = String::new();
        match &directory {
            Ok(directory) => directory
                .open_file(&path, false)?
                .read_to_string(&mut text)?,
            // Builtin-only batches can also be read from inputs without a project directory.
            Err(_) => File::open(path)?.read_to_string(&mut text)?,
        };
        Ok(Self { text, directory })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Manifest {
    abi_version: u32,
    #[serde(default)]
    modules: Vec<ModuleConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModuleConfig {
    name: String,
    source: PathBuf,
    #[serde(default)]
    exports: Vec<ExportDeclaration>,
}

pub(crate) struct ModuleSource {
    pub(crate) path: PathBuf,
    pub(crate) text: Arc<str>,
}

#[derive(Default)]
pub(crate) struct Modules {
    registry: Registry,
    sources: Vec<ModuleSource>,
}

impl Modules {
    pub(crate) fn registry(&self) -> &Registry {
        &self.registry
    }

    pub(crate) fn load(batch: &BatchInput, max_width: u32) -> Result<Self, String> {
        let directory = batch
            .directory
            .as_ref()
            .map_err(|error| format!("cannot locate Qsh.toml: {error}"))?;
        let config_path = directory.path.join("Qsh.toml");
        let config_error = |error| format!("{}: {error}", config_path.display());
        let manifest_path = directory
            .resolve(Path::new("Qsh.toml"))
            .map_err(config_error)?;
        let config = directory.read_text(&manifest_path).map_err(config_error)?;
        let manifest: Manifest =
            toml::from_str(&config).map_err(|error| config_error(error.to_string()))?;
        let (declarations, paths) = manifest
            .modules
            .into_iter()
            .map(|module| {
                (
                    ModuleDeclaration {
                        name: module.name,
                        exports: module.exports,
                    },
                    module.source,
                )
            })
            .unzip::<_, _, Vec<_>, Vec<_>>();
        let registry =
            Registry::new(manifest.abi_version, declarations, max_width).map_err(config_error)?;

        let mut captured: BTreeMap<PathBuf, Arc<str>> = BTreeMap::new();
        let mut total_bytes = 0;
        let mut sources = Vec::with_capacity(paths.len());
        for (name, path) in registry.module_names().zip(paths) {
            let source_error = |error| {
                config_error(format!(
                    "module `{name}` source {}: {error}",
                    path.display()
                ))
            };
            if path.extension().is_none_or(|ext| ext != "qli") {
                return Err(source_error("expected a .qli file".into()));
            }
            let path = directory.resolve(&path).map_err(source_error)?;
            let text = if let Some(text) = captured.get(&path) {
                Arc::clone(text)
            } else {
                let text: Arc<str> = directory.read_text(&path).map_err(source_error)?.into();
                captured.insert(path.clone(), Arc::clone(&text));
                text
            };
            total_bytes += text.len();
            if total_bytes > MAX_MODULE_BYTES {
                return Err(source_error(format!(
                    "module sources exceed {MAX_MODULE_BYTES} bytes"
                )));
            }
            sources.push(ModuleSource { path, text });
        }
        Ok(Self { registry, sources })
    }

    pub(crate) fn sources(&self) -> impl Iterator<Item = (&str, &ModuleSource)> {
        self.registry.module_names().zip(&self.sources)
    }
}

struct Directory {
    path: PathBuf,
    #[cfg(unix)]
    handle: File,
}

impl Directory {
    fn open(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        let handle = {
            use rustix::fs::{Mode, OFlags, open};
            File::from(open(
                path,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )?)
        };
        Ok(Self {
            path: path.to_owned(),
            #[cfg(unix)]
            handle,
        })
    }

    fn resolve(&self, relative: &Path) -> Result<PathBuf, String> {
        if relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
        {
            return Err("expected a relative path without parent traversal".into());
        }
        let path = fs::canonicalize(self.path.join(relative)).map_err(|error| error.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;

            let held = self.handle.metadata().map_err(|error| error.to_string())?;
            let current = fs::metadata(&self.path).map_err(|error| error.to_string())?;
            if (held.dev(), held.ino()) != (current.dev(), current.ino()) {
                return Err("batch directory was replaced".into());
            }
        }
        if !path.starts_with(&self.path) {
            return Err("path resolves outside the Qsh.toml directory".into());
        }
        Ok(path)
    }

    fn read_text(&self, path: &Path) -> Result<String, String> {
        let file = self
            .open_file(path, true)
            .map_err(|error| error.to_string())?;
        if !file
            .metadata()
            .map_err(|error| error.to_string())?
            .is_file()
        {
            return Err("expected a regular file".into());
        }
        let mut text = String::new();
        file.take(MAX_FILE_BYTES + 1)
            .read_to_string(&mut text)
            .map_err(|error| error.to_string())?;
        if text.len() as u64 > MAX_FILE_BYTES {
            return Err(format!("file exceeds {MAX_FILE_BYTES} bytes"));
        }
        Ok(text)
    }

    #[cfg(unix)]
    fn open_file(&self, path: &Path, nonblocking: bool) -> io::Result<File> {
        use rustix::fs::{Mode, OFlags, openat};

        // The canonical path may have followed an internal symlink. Walk its
        // resolved components under the held root without following new links.
        let relative = path
            .strip_prefix(&self.path)
            .expect("resolved beneath module root");
        let mut parent = self.handle.try_clone()?;
        let mut components = relative.components().peekable();
        while let Some(component) = components.next() {
            let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let flags = if components.peek().is_some() {
                flags | OFlags::DIRECTORY
            } else if nonblocking {
                flags | OFlags::NONBLOCK
            } else {
                flags
            };
            parent = File::from(openat(
                &parent,
                component.as_os_str(),
                flags,
                Mode::empty(),
            )?);
        }
        Ok(parent)
    }

    #[cfg(not(unix))]
    fn open_file(&self, path: &Path, _nonblocking: bool) -> io::Result<File> {
        File::open(path)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn keeps_the_module_root_of_the_batch_that_was_read() {
        let original = tempfile::tempdir().unwrap();
        let replacement = tempfile::tempdir().unwrap();
        let entry = tempfile::tempdir().unwrap();
        for (project, name) in [(&original, "original"), (&replacement, "replacement")] {
            let root = project.path();
            fs::write(root.join("job.qsh"), format!("# {name}\n")).unwrap();
            fs::write(
                root.join("Qsh.toml"),
                format!("abi-version = 1\n[[modules]]\nname = {name:?}\nsource = \"impl.qli\"\n"),
            )
            .unwrap();
            fs::write(root.join("impl.qli"), format!("// {name}\n")).unwrap();
        }

        let path = entry.path().join("job.qsh");
        symlink(original.path().join("job.qsh"), &path).unwrap();
        let input = BatchInput::open(&path).unwrap();
        fs::remove_file(&path).unwrap();
        symlink(replacement.path().join("job.qsh"), &path).unwrap();

        assert_eq!(input.text, "# original\n");
        let modules = Modules::load(&input, 11).unwrap();
        let (name, source) = modules.sources().next().unwrap();
        assert_eq!(name, "original");
        assert_eq!(&*source.text, "// original\n");
    }
}
