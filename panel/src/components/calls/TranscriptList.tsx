import type { TranscriptLine } from '../../callsApi';

interface TranscriptListProps {
  transcript: TranscriptLine[];
}

export function TranscriptList({ transcript }: TranscriptListProps): React.JSX.Element {
  if (transcript.length === 0) {
    return <p>No transcript captured.</p>;
  }
  return (
    <ol className="transcript-list">
      {transcript.map((line) => (
        <li key={line.id} className={`transcript-line transcript-${line.role}`}>
          <p className="transcript-meta">
            <span className="transcript-role">{line.role}</span> · <span>{line.ts}</span>
          </p>
          <p className="transcript-text">{line.text_masked}</p>
        </li>
      ))}
    </ol>
  );
}
