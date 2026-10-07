// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// WPF test fixture code-behind for computer-use accessibility testing (Windows).

using System.Windows;
using System.Windows.Automation;
using System.Windows.Input;

namespace AgentHarbor.Fixture.Wpf
{
    public partial class MainWindow : Window
    {
        public MainWindow()
        {
            InitializeComponent();

            // The initial value goes through SetStatus rather than relying on
            // the XAML `Text` alone, so the automation name is populated from
            // the same place that later updates it.  Without this the label's
            // UIA name would be its text on first read and the tracked value
            // afterwards — two mechanisms for one property.
            SetStatus("Status: Ready");
        }

        // Keep the status label's UIA name equal to its displayed text.
        //
        // golden-contract.json names this node "Status: Ready", not "Status",
        // and a tree reader sees AutomationProperties.Name when one is set.
        // The AppKit fixture solves the same problem in `setStatusText:`; this
        // is the WPF spelling of it.
        private void SetStatus(string text)
        {
            StatusText.Text = text;
            AutomationProperties.SetName(StatusText, text);
        }

        private void LoginButton_Click(object sender, RoutedEventArgs e)
        {
            SetStatus("Status: Logged in");
        }

        // Ctrl+S, via ApplicationCommands.Save (see MainWindow.xaml).
        //
        // "Status: Saved" is the AppKit fixture's wording for the same action,
        // and the two fixtures are asserted against the same contract, so the
        // observable effect of the Save shortcut must not differ by platform.
        //
        // This is behaviour, not a test hook: it is reachable only through the
        // keyboard or the command it is bound to, exposes no API for a test to
        // call, and would be here in a fixture nobody automated.
        private void SaveCommand_Executed(object sender, ExecutedRoutedEventArgs e)
        {
            SetStatus("Status: Saved");
        }
    }
}
