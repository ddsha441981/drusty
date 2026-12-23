import { Link } from 'react-router-dom';

export function OverviewPage(): React.JSX.Element {
  return (
    <section aria-labelledby="overview-title">
      <h1 id="overview-title">Overview</h1>
      <p className="muted">Live call status and recent activity will appear here.</p>
      <p>
        <Link to="/live">Open live calls</Link>
      </p>
      <div className="card-grid">
        <article className="card" aria-labelledby="calls-card-title">
          <h2 id="calls-card-title">Calls</h2>
          <p>Answer, take a message, or decline a ringing call.</p>
        </article>
        <article className="card" aria-labelledby="providers-card-title">
          <h2 id="providers-card-title">Providers</h2>
          <p>Manage voice, speech, and brain provider keys.</p>
        </article>
        <article className="card" aria-labelledby="modes-card-title">
          <h2 id="modes-card-title">Modes</h2>
          <p>Control how the AI secretary handles each call.</p>
        </article>
      </div>
    </section>
  );
}
