import { memo, useEffect, useState } from "react";
import { ResponseSizeLimit } from "../../../../api/bounded-bytes";
import {
  downloadPatchUrl,
  isPatchScopeChanged,
  isRichPatch,
  PatchFormattingLimit,
  readPatch,
} from "../../../../api/changes";
import type { PatchDiscussion, PatchFile } from "../../../../api/generated/changes";
import { providers } from "../../../../api/providers";
import { Icon } from "../../../../components/Icon";
import { Empty } from "../../../../components/Empty";
import { Loading } from "../../../../components/Loading";
import { Notice } from "../../../../components/Notice";
import { useResource } from "../../../../hooks/useResource";
import { ChangesThread } from "../ChangesThread";
import { DiffCount } from "../DiffCount";
import { FileKind } from "../FileKind";
import { splitPath } from "../file-search";
import { PatchDocumentView } from "./PatchDocumentView";
import { PatchSource } from "./PatchSource";
import type { PatchLine, SourcePosition } from "./position";
import type { PatchReadQueue } from "./read-queue";
import { PATCH_WAITING } from "./readiness";
import type { PatchScroll } from "./usePatchScroll";
import "./patch.css";

type ContentsProps = {
  readonly file: PatchFile;
  readonly read: PatchReadQueue;
  readonly scroll: PatchScroll;
  readonly threads: readonly PatchDiscussion[];
  readonly visible: boolean;
  readonly sourcePosition: SourcePosition | "start" | "away" | undefined;
  readonly sourceLine: PatchLine | undefined;
  readonly entrySide: "start" | "end" | undefined;
  readonly onSourceChanged: () => void;
};

export const FilePatch = memo(function FilePatch({
  file,
  read,
  scroll,
  threads,
  source,
  position,
  admitted,
  visible,
  sourcePosition,
  sourceLine,
  entrySide,
  onSourceChanged,
}: {
  readonly file: PatchFile;
  readonly read: PatchReadQueue;
  readonly scroll: PatchScroll;
  readonly threads: readonly PatchDiscussion[];
  readonly source: string | undefined;
  readonly position: number;
  readonly admitted: boolean;
  readonly visible: boolean;
  readonly sourcePosition: SourcePosition | "start" | "away" | undefined;
  readonly sourceLine: PatchLine | undefined;
  readonly entrySide: "start" | "end" | undefined;
  readonly onSourceChanged: () => void;
}) {
  return (
    <section
      className="selected-patch"
      aria-label={`Patch for ${file.newPath}`}
      data-file-position={position}
    >
      <header className="patch-toolbar">
        <div className="patch-file-title" tabIndex={-1}>
          <h3>
            <code>
              {file.renamed && (
                <>
                  <PatchPathText path={file.oldPath} /> →{" "}
                </>
              )}
              <PatchPathText path={file.newPath} />
            </code>
          </h3>
          <span className="patch-file-kind">
            <FileKind file={file} />
          </span>
        </div>
        <div className="patch-links" hidden={file.availability !== "complete" && !source}>
          {file.availability === "complete" && (
            <a
              href={downloadPatchUrl(file)}
              aria-label="Download full patch source"
              title="Download full patch source"
            >
              <Icon name="download" size={14} />
            </a>
          )}
          {source && (
            <a
              href={`${source}${providers().gitHosting.changesSuffix}`}
              target="_blank"
              rel="noreferrer"
              aria-label={`Open changes in ${providers().gitHosting.name}`}
              title={`Open changes in ${providers().gitHosting.name}`}
            >
              <Icon name="external" size={13} />
            </a>
          )}
        </div>
        <DiffCount file={file} />
      </header>
      {file.availability !== "complete" ? (
        <Notice>{availability(file.availability, providers().gitHosting.name)}</Notice>
      ) : admitted ? (
        <PatchContents
          file={file}
          read={read}
          scroll={scroll}
          threads={threads}
          visible={visible}
          sourcePosition={sourcePosition}
          sourceLine={sourceLine}
          entrySide={entrySide}
          onSourceChanged={onSourceChanged}
        />
      ) : (
        <div className={PATCH_WAITING} aria-hidden="true" />
      )}
      {file.availability !== "complete" &&
        threads.map((thread) => (
          <ChangesThread key={thread.discussionId} thread={thread} outside />
        ))}
    </section>
  );
});

function PatchPathText({ path }: { readonly path: string }) {
  const { cut, name } = splitPath(path);
  return (
    <>
      {cut > 0 && <span className="patch-folder">{path.slice(0, cut)}</span>}
      {name}
    </>
  );
}

function PatchContents(props: ContentsProps) {
  const [overLimit, setOverLimit] = useState(false);
  if (overLimit || !isRichPatch(props.file))
    return (
      <>
        <PatchSource
          file={props.file}
          read={props.read}
          scroll={props.scroll}
          threads={props.threads}
          position={props.sourcePosition}
          line={props.sourceLine}
          entrySide={props.entrySide}
          onSourceChanged={props.onSourceChanged}
        />
        {!props.file.patchETag &&
          props.threads.map((thread) => (
            <ChangesThread key={thread.discussionId} thread={thread} outside />
          ))}
      </>
    );
  return <RichPatch {...props} onLimit={() => setOverLimit(true)} />;
}

function RichPatch({
  file,
  read,
  threads,
  visible,
  onLimit,
  onSourceChanged,
}: ContentsProps & { readonly onLimit: () => void }) {
  const [seen, setSeen] = useState(visible);
  if (visible && !seen) setSeen(true);
  const patch = useResource(JSON.stringify([file.revision, file.fileId]), async (signal) => {
    try {
      return {
        cursor: "",
        data: await read(signal, visible ? "foreground" : "ahead", () => readPatch(file, signal)),
      };
    } catch (error) {
      if (
        !signal.aborted &&
        (error instanceof PatchFormattingLimit || error instanceof ResponseSizeLimit)
      )
        onLimit();
      throw error;
    }
  });
  const stale = isPatchScopeChanged(patch.errorCause);
  useEffect(() => {
    if (stale) onSourceChanged();
  }, [stale, onSourceChanged]);
  const body = patch.data;
  const ready = Boolean(body && (seen || (file.lineCount ?? 0) <= 128));
  return (
    <>
      {patch.error && !stale && <Notice retry={patch.retry}>{patch.error}</Notice>}
      {(patch.pending || (body && !ready)) && (
        <div className={PATCH_WAITING}>
          {patch.pending && visible && <Loading label="Loading patch…" />}
        </div>
      )}
      {body?.text === "" && <Empty title="This file has an empty patch" />}
      {body && ready && <PatchDocumentView file={file} text={body.text} discussions={threads} />}
      {!body &&
        patch.error &&
        threads.map((thread) => (
          <ChangesThread key={thread.discussionId} thread={thread} outside />
        ))}
    </>
  );
}

function availability(state: PatchFile["availability"], gitHostingName: string) {
  switch (state) {
    case "binary":
      return "This binary file has no text patch.";
    case "provider_limited":
      return `${gitHostingName} omitted the patch for this file.`;
    case "incomplete":
      return `${gitHostingName} returned incomplete patch coverage.`;
    default:
      return "The selected patch is unavailable.";
  }
}
