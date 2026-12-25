import { NavLink, Outlet } from 'react-router-dom';
import { logout } from '../api';

const NAV_ITEMS = [
  { to: '/', label: 'Overview', end: true },
  { to: '/live', label: 'Live', end: false },
  { to: '/calls', label: 'Calls', end: false },
  { to: '/providers', label: 'Providers', end: false },
  { to: '/modes', label: 'Modes', end: false },
  { to: '/budgets', label: 'Budgets', end: false },
  { to: '/health', label: 'Health', end: false },
];

export function Layout({ onLogout }: { onLogout: () => void }): React.JSX.Element {
  const onSignOut = async (): Promise<void> => {
    await logout();
    onLogout();
  };

  return (
    <div className="app-shell">
      <a className="skip-link" href="#main">
        Skip to content
      </a>
      <header className="topbar">
        <span className="brand">drusty</span>
        <nav aria-label="Main">
          <ul className="nav-list">
            {NAV_ITEMS.map((item) => (
              <li key={item.to}>
                <NavLink to={item.to} end={item.end} className="nav-link">
                  {item.label}
                </NavLink>
              </li>
            ))}
          </ul>
        </nav>
        <button type="button" className="secondary" onClick={() => void onSignOut()}>
          Sign out
        </button>
      </header>
      <main id="main" className="content">
        <Outlet />
      </main>
    </div>
  );
}
