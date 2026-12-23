import { Link } from 'react-router-dom';

export function NotFoundPage(): React.JSX.Element {
  return (
    <section aria-labelledby="notfound-title">
      <h1 id="notfound-title">Page not found</h1>
      <p className="muted">
        The requested page does not exist. <Link to="/">Back to overview</Link>
      </p>
    </section>
  );
}
