//! The step before a compile that reads one PBF: the roads of one or more
//! extracts, cut to the request's clip polygon, written as one PBF in the
//! compile's scratch directory.
//!
//! Each extract is cut on its own ([`extract_pbf`]) down to what a compile
//! reads: the road ways with a node inside the polygon, whole, with all
//! their nodes; the tagged nodes a compile keeps; and the relations it reads
//! with one of those as a member. Without a polygon that is every road of
//! the extract. The cuts are then merged ([`merge_files_with_progress`]):
//! an object several of them hold is taken from the newest extract. The
//! rest of the compile runs on the result as on any extract, so a clipped
//! or merged package is the one a compile of such an extract would write.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use osm_pbf_ingest::blob_index::{ObjectKind, PbfBlobIndex};
use osm_pbf_ingest::changes::{BaseIndex, MergeOptions, merge_files_with_progress};
use osm_pbf_ingest::extract::{ExtractOptions, ExtractProgress, ExtractStage, Region, extract_pbf};
use osm_pbf_ingest::{INGEST_CANCELLED, TagLookup, TagsRef};
use wayfarer_package::clip::ClipPolygon;

use crate::job::Job;
use crate::{CompileError, CompileStage, is_kept_node, is_road_way};

/// The share of the step the cuts take when a merge follows them.
const CUT_SHARE: f64 = 0.8;

/// Extracts further apart than this get a warning, in seconds.
const DATE_GAP_S: i64 = 24 * 60 * 60;

/// What to cut and merge before the compile.
#[derive(Debug, Clone)]
pub(crate) struct InputPreparation {
    /// The request's extracts, in its order.
    pub(crate) inputs: Vec<PathBuf>,
    pub(crate) clip: Option<Arc<ClipPolygon>>,
    /// The request's country, which every extract's roads get.
    pub(crate) country: Option<String>,
}

/// The one PBF the compile reads.
#[derive(Debug)]
pub(crate) struct PreparedInput {
    /// In the compile's scratch directory.
    pub(crate) path: PathBuf,
    /// What the caller should know about the extracts, in English.
    pub(crate) warnings: Vec<String>,
}

/// An extract to cut, with what its header says.
struct Extract<'a> {
    path: &'a Path,
    byte_len: u64,
    /// The date of its data (seconds since 1970), if recorded.
    timestamp: Option<i64>,
}

/// One cut's file.
struct Cut {
    path: PathBuf,
    extract: usize,
    objects: u64,
    ways: u64,
    sorted: bool,
}

impl InputPreparation {
    /// Cuts and merges the extracts into a file in `dir`, on rayon's current
    /// pool.
    pub(crate) fn run(&self, dir: &Path, job: &Job<'_>) -> Result<PreparedInput, CompileError> {
        job.check()?;
        job.report(
            CompileStage::PrepareInput,
            Some(0.0),
            0,
            "Reading the extracts' headers",
        );
        std::fs::create_dir_all(dir).map_err(|error| {
            CompileError::Failed(format!("Failed to create {}: {error}", dir.display()))
        })?;
        let mut extracts = Vec::with_capacity(self.inputs.len());
        for path in &self.inputs {
            extracts.push(read_header(path)?);
            job.check()?;
        }
        let mut warnings = Vec::new();
        self.sort_by_date(&mut extracts, &mut warnings);

        let mut cuts = self.cut(&extracts, dir, job)?;
        self.check_roads(&extracts, &cuts, &mut warnings)?;
        cuts.retain(|cut| {
            let empty = cut.objects == 0;
            if empty {
                let _ = std::fs::remove_file(&cut.path);
            }
            !empty
        });
        let path = match cuts.as_slice() {
            [only] => only.path.clone(),
            _ => merge(&extracts, &cuts, dir, job)?,
        };
        if self.inputs.len() > 1
            && let Some(country) = &self.country
        {
            warnings.push(format!(
                "every extract's roads are read as {country}'s: a speed limit tagged only as \
                 `urban` or `rural`, without a country, gets {country}'s value"
            ));
        }
        job.check()?;
        job.report(
            CompileStage::PrepareInput,
            Some(1.0),
            0,
            "Prepared the roads to compile",
        );
        Ok(PreparedInput { path, warnings })
    }

    /// Puts the newest extract first, which the merge takes shared objects
    /// from; the request's order when a date is missing.
    fn sort_by_date(&self, extracts: &mut [Extract<'_>], warnings: &mut Vec<String>) {
        if extracts.len() < 2 {
            return;
        }
        let undated: Vec<String> = extracts
            .iter()
            .filter(|extract| extract.timestamp.is_none())
            .map(|extract| name(extract.path))
            .collect();
        if !undated.is_empty() {
            warnings.push(format!(
                "{} {} no date: where the extracts overlap, the first one given is used",
                undated.join(", "),
                if undated.len() == 1 { "has" } else { "have" },
            ));
            return;
        }
        extracts.sort_by_key(|extract| std::cmp::Reverse(extract.timestamp));
        let (Some(newest), Some(oldest)) = (extracts.first(), extracts.last()) else {
            return;
        };
        let gap = newest.timestamp.unwrap_or(0) - oldest.timestamp.unwrap_or(0);
        if gap > DATE_GAP_S {
            let days = (gap + DATE_GAP_S / 2) / DATE_GAP_S;
            warnings.push(format!(
                "{} is {days} day{} older than {}: where the extracts overlap, the newest one is \
                 used, and roads that changed in between may not join",
                name(oldest.path),
                if days == 1 { "" } else { "s" },
                name(newest.path),
            ));
        }
    }

    /// Writes each extract's roads inside each part of the clip, extracts in
    /// the order given.
    fn cut(
        &self,
        extracts: &[Extract<'_>],
        dir: &Path,
        job: &Job<'_>,
    ) -> Result<Vec<Cut>, CompileError> {
        let regions: Vec<Region> = match &self.clip {
            Some(clip) => clip.parts().map(Region::Polygon).collect(),
            None => vec![Region::All],
        };
        let merged = extracts.len() * regions.len() > 1;
        let share = if merged { CUT_SHARE } else { 1.0 };
        let total: u64 = extracts.iter().map(|extract| extract.byte_len.max(1)).sum();
        let total = total as f64 * regions.len() as f64;
        let mut done = 0.0;
        let mut cuts = Vec::with_capacity(extracts.len() * regions.len());
        for (index, extract) in extracts.iter().enumerate() {
            let message = match &self.clip {
                Some(_) => format!("Cutting {} to the clip polygon", name(extract.path)),
                None => format!("Reading the roads of {}", name(extract.path)),
            };
            for region in &regions {
                let path = dir.join(format!("cut-{}.osm.pbf", cuts.len()));
                let options = ExtractOptions::new().region(region.clone()).keep(is_read);
                let size = extract.byte_len.max(1) as f64;
                let report = extract_pbf(
                    extract.path,
                    &path,
                    &options,
                    |progress| {
                        job.report(
                            CompileStage::PrepareInput,
                            Some(share * (done + size * cut_fraction(&progress)) / total),
                            0,
                            message.as_str(),
                        );
                    },
                    || job.cancelled(),
                )
                .map_err(|error| failure(job, extract.path, error))?;
                job.check()?;
                done += size;
                cuts.push(Cut {
                    path,
                    extract: index,
                    objects: report.nodes + report.ways + report.relations,
                    ways: report.ways,
                    sorted: report.sorted,
                });
            }
        }
        if merged && let Some(unsorted) = cuts.iter().find(|cut| !cut.sorted) {
            return Err(CompileError::Failed(format!(
                "{} is not sorted by type and id, which joining extracts needs: sort it first \
                 (`osmium sort`)",
                extracts[unsorted.extract].path.display()
            )));
        }
        Ok(cuts)
    }

    /// Fails when no extract has a road left, and warns of those that have
    /// none.
    fn check_roads(
        &self,
        extracts: &[Extract<'_>],
        cuts: &[Cut],
        warnings: &mut Vec<String>,
    ) -> Result<(), CompileError> {
        let place = match &self.clip {
            Some(_) => " inside the clip polygon",
            None => "",
        };
        let without: Vec<String> = extracts
            .iter()
            .enumerate()
            .filter(|(index, _)| {
                cuts.iter()
                    .all(|cut| cut.extract != *index || cut.ways == 0)
            })
            .map(|(_, extract)| name(extract.path))
            .collect();
        if without.len() == extracts.len() {
            return Err(CompileError::Failed(format!(
                "{} {} no roads{place}",
                without.join(", "),
                if without.len() == 1 { "has" } else { "have" },
            )));
        }
        warnings.extend(
            without
                .iter()
                .map(|extract| format!("{extract} has no roads{place}")),
        );
        Ok(())
    }
}

/// Reads an extract's header, refusing the files a cut would silently lose
/// roads of.
fn read_header(path: &Path) -> Result<Extract<'_>, CompileError> {
    let failed = |error: String| CompileError::Failed(format!("{}: {error}", path.display()));
    let byte_len = std::fs::metadata(path)
        .map_err(|error| failed(error.to_string()))?
        .len();
    let index = PbfBlobIndex::scan(path).map_err(|error| failed(error.to_string()))?;
    let header = index.header();
    if header.locations_on_ways() {
        return Err(failed(
            "it stores node locations on its ways (`osmium add-locations-to-ways`), and such \
             a file can't be clipped or joined: use the extract it was made from"
                .into(),
        ));
    }
    Ok(Extract {
        path,
        byte_len,
        timestamp: header.replication_timestamp,
    })
}

/// Merges the cuts into one file, the first cut's copy of an object winning,
/// and removes them.
fn merge(
    extracts: &[Extract<'_>],
    cuts: &[Cut],
    dir: &Path,
    job: &Job<'_>,
) -> Result<PathBuf, CompileError> {
    let output = dir.join("merged.osm.pbf");
    let mut indexes = Vec::with_capacity(cuts.len());
    for cut in cuts {
        let index = BaseIndex::scan(&cut.path, false)
            .map_err(|error| failure(job, extracts[cut.extract].path, error))?;
        job.check()?;
        indexes.push(index);
    }
    let inputs: Vec<&BaseIndex> = indexes.iter().collect();
    merge_files_with_progress(
        &inputs,
        &output,
        &MergeOptions::default(),
        |blobs_read, blobs_total| {
            if job.cancelled() {
                return Err(INGEST_CANCELLED.into());
            }
            let fraction = blobs_read as f64 / blobs_total.max(1) as f64;
            job.report(
                CompileStage::PrepareInput,
                Some(CUT_SHARE + (1.0 - CUT_SHARE) * fraction),
                0,
                "Joining the extracts' roads",
            );
            Ok(())
        },
    )
    .map_err(|error| {
        if job.cancelled() {
            CompileError::Cancelled
        } else {
            CompileError::Failed(format!("Failed to join the extracts: {error}"))
        }
    })?;
    for cut in cuts {
        let _ = std::fs::remove_file(&cut.path);
    }
    Ok(output)
}

/// Whether a compile reads the object: its road ways, the tagged nodes it
/// keeps, and the relations it takes restrictions, routes and lane
/// connectivity from. (Every node of a kept way is kept whatever this says.)
fn is_read(kind: ObjectKind, tags: &TagsRef<'_>) -> bool {
    match kind {
        ObjectKind::Node => is_kept_node(tags),
        ObjectKind::Way => is_road_way(tags),
        ObjectKind::Relation => matches!(
            tags.tag("type"),
            Some("restriction" | "route" | "connectivity")
        ),
    }
}

/// The share of a cut done, its passes counted alike.
fn cut_fraction(progress: &ExtractProgress) -> f64 {
    let pass = match progress.stage {
        ExtractStage::Nodes => 0.0,
        ExtractStage::Ways => 1.0,
        ExtractStage::Relations => 2.0,
        _ => 3.0,
    };
    ((pass + progress.fraction()) / 4.0).clamp(0.0, 1.0)
}

fn failure(job: &Job<'_>, path: &Path, error: String) -> CompileError {
    if error == INGEST_CANCELLED || job.cancelled() {
        CompileError::Cancelled
    } else if error.contains(&*path.to_string_lossy()) {
        CompileError::Failed(error)
    } else {
        CompileError::Failed(format!("{}: {error}", path.display()))
    }
}

/// An extract's file name, as messages give it.
fn name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}
