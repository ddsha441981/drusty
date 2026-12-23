import { createContext, useContext, useEffect, useState } from 'react';
import type { ReactNode } from 'react';
import { fetchSession } from './api';

export type AuthStatus = 'loading' | 'authenticated' | 'anonymous';

interface AuthContextValue {
  status: AuthStatus;
  setAuthenticated: (value: boolean) => void;
}

const AuthContext = createContext<AuthContextValue | null>(null);

export function AuthProvider({ children }: { children: ReactNode }): React.JSX.Element {
  const [status, setStatus] = useState<AuthStatus>('loading');

  useEffect(() => {
    let active = true;
    void fetchSession().then((ok) => {
      if (active) {
        setStatus(ok ? 'authenticated' : 'anonymous');
      }
    });
    return () => {
      active = false;
    };
  }, []);

  const setAuthenticated = (value: boolean): void => {
    setStatus(value ? 'authenticated' : 'anonymous');
  };

  return (
    <AuthContext.Provider value={{ status, setAuthenticated }}>{children}</AuthContext.Provider>
  );
}

export function useAuth(): AuthContextValue {
  const value = useContext(AuthContext);
  if (value === null) {
    throw new Error('useAuth must be used within AuthProvider');
  }
  return value;
}
