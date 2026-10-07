// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// Code-behind for the WPF fixture's application definition.  Intentionally
// empty: everything the fixture does lives in MainWindow.  The partial class
// exists so the markup compiler has a type to complete, and completing it is
// what produces the `Main` entry point.

using System.Windows;

namespace AgentHarbor.Fixture.Wpf
{
    public partial class App : Application
    {
    }
}
