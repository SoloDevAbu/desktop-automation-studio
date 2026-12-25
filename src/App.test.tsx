import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { APP_NAME, App } from './App.tsx';

describe('App', () => {
  it('shows the app name and the empty state', () => {
    render(<App />);

    expect(screen.getByRole('heading', { level: 1, name: APP_NAME })).toBeInTheDocument();
    expect(screen.getByRole('heading', { level: 2, name: 'No workflows yet' })).toBeInTheDocument();
  });
});
